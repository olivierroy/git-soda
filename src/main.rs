mod git;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
        MouseButton, MouseEvent, MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use git::{Area, Diff, FileEntry, Operation, Repo};
use ratatui::{
    prelude::*,
    widgets::{
        Block, Clear, List, ListItem, ListState, Paragraph, Scrollbar, ScrollbarOrientation,
        ScrollbarState, Wrap,
    },
};
use std::{
    io::{self, Write},
    path::PathBuf,
    time::{Duration, Instant},
};
use syntect::{easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet};

#[derive(Clone, Copy)]
enum Action {
    Stage,
    Unstage,
    Revert,
    Delete,
    StageFile,
    UnstageFile,
    RevertFile,
    CopyPath,
    CopyLines,
}
type Menu = (u16, u16, Vec<(String, Action)>);

#[derive(Clone, Copy)]
enum Pane {
    Files,
    Diff,
}

#[derive(Clone, Copy)]
struct ScrollDrag {
    pane: Pane,
    grab_offset: u16,
}

struct ScrollGeometry {
    rect: Rect,
    track_top: u16,
    track_len: u16,
    thumb_start: u16,
    thumb_len: u16,
    max_scroll: usize,
}

struct App {
    repo: Repo,
    files: Vec<FileEntry>,
    file: usize,
    diff: Option<Diff>,
    anchor: Option<usize>,
    end: Option<usize>,
    dragging: bool,
    scroll_drag: Option<ScrollDrag>,
    focus_diff: bool,
    diff_cursor: usize,
    menu_cursor: usize,
    scroll: usize,
    file_scroll: usize,
    files_rect: Rect,
    diff_rect: Rect,
    footer_rect: Rect,
    commit_rect: Rect,
    menu: Option<Menu>,
    confirm: Option<(String, Action)>,
    message: String,
    edit_message: bool,
    notice: String,
    quit: bool,
    syntax: SyntaxSet,
    themes: ThemeSet,
    last_refresh: Instant,
}
impl App {
    fn new(repo: Repo) -> Result<Self, String> {
        let mut s = Self {
            repo,
            files: vec![],
            file: 0,
            diff: None,
            anchor: None,
            end: None,
            dragging: false,
            scroll_drag: None,
            focus_diff: false,
            diff_cursor: 0,
            menu_cursor: 0,
            scroll: 0,
            file_scroll: 0,
            files_rect: Rect::default(),
            diff_rect: Rect::default(),
            footer_rect: Rect::default(),
            commit_rect: Rect::default(),
            menu: None,
            confirm: None,
            message: String::new(),
            edit_message: false,
            notice: "Select a file, then drag over changed lines. Right-click for actions.".into(),
            quit: false,
            syntax: SyntaxSet::load_defaults_newlines(),
            themes: ThemeSet::load_defaults(),
            last_refresh: Instant::now(),
        };
        s.refresh()?;
        Ok(s)
    }
    fn entry(&self) -> Option<&FileEntry> {
        self.files.get(self.file)
    }
    fn file_rows(&self) -> Vec<Option<usize>> {
        let mut out = Vec::new();
        let mut last = None;
        for (i, f) in self.files.iter().enumerate() {
            if last != Some(f.area) {
                out.push(None);
                last = Some(f.area)
            }
            out.push(Some(i));
        }
        out
    }
    fn open_menu(&mut self, x: u16, y: u16, diff: bool) {
        let items = self.menu_items(diff);
        if items.is_empty() {
            self.notice = "No line actions available for this file".into();
            return;
        }
        let (w, h) = crossterm::terminal::size().unwrap_or((80, 24));
        let width = 30u16.min(w);
        let height = (items.len() as u16 + 2).min(h);
        self.menu_cursor = 0;
        self.menu = Some((
            x.min(w.saturating_sub(width)),
            y.min(h.saturating_sub(height)),
            items,
        ));
    }
    fn refresh(&mut self) -> Result<(), String> {
        let previous = self.entry().map(|f| (f.path.clone(), f.area));
        self.files = self.repo.status()?;
        self.file = previous
            .and_then(|(p, a)| self.files.iter().position(|f| f.path == p && f.area == a))
            .unwrap_or(self.file.min(self.files.len().saturating_sub(1)));
        self.load_diff();
        self.last_refresh = Instant::now();
        Ok(())
    }
    fn poll_changes(&mut self) {
        if self.last_refresh.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_refresh = Instant::now();
        if self.confirm.is_some()
            || self.dragging
            || self.scroll_drag.is_some()
            || self.menu.is_some()
        {
            return;
        }
        let files = match self.repo.status() {
            Ok(files) => files,
            Err(e) => {
                self.notice = format!("Refresh failed: {e}");
                return;
            }
        };
        let current_diff = self.entry().and_then(|f| self.repo.diff(f).ok());
        let diff_changed = match (&self.diff, &current_diff) {
            (Some(old), Some(new)) => old.raw != new.raw || old.rows != new.rows,
            (None, None) => false,
            _ => true,
        };
        if files != self.files || diff_changed {
            if let Err(e) = self.refresh() {
                self.notice = format!("Refresh failed: {e}");
            } else {
                self.notice = "Repository changed; view refreshed".into();
            }
        }
    }
    fn load_diff(&mut self) {
        self.anchor = None;
        self.end = None;
        self.scroll = 0;
        self.diff_cursor = 0;
        self.diff = match self.entry() {
            Some(f) => match self.repo.diff(f) {
                Ok(d) => Some(d),
                Err(e) => {
                    self.notice = e;
                    None
                }
            },
            None => None,
        };
    }
    fn selected(&self) -> Vec<usize> {
        match (self.anchor, self.end) {
            (Some(a), Some(b)) => (a.min(b)..=a.max(b)).collect(),
            _ => vec![],
        }
    }
    fn selected_diff_text(&self) -> Result<String, String> {
        let diff = self.diff.as_ref().ok_or("No diff selected")?;
        let selected = self.selected();
        if selected.is_empty() {
            return Err("Select diff lines first".into());
        }
        Ok(selected
            .into_iter()
            .filter_map(|i| diff.rows.get(i))
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"))
    }
    fn shortcuts(&self) -> Vec<(&'static str, KeyCode)> {
        if self.confirm.is_some() {
            return vec![
                ("y Yes", KeyCode::Char('y')),
                ("n Cancel", KeyCode::Char('n')),
            ];
        }
        if self.menu.is_some() {
            return vec![
                ("↑↓ Navigate", KeyCode::Down),
                ("Enter Select", KeyCode::Enter),
                ("Esc Close", KeyCode::Esc),
            ];
        }
        if self.edit_message {
            return vec![
                ("Enter Finish", KeyCode::Enter),
                ("Esc Close", KeyCode::Esc),
                ("Backspace Delete", KeyCode::Backspace),
            ];
        }
        let mut keys = vec![
            ("Tab Switch pane", KeyCode::Tab),
            ("↑↓ Move", KeyCode::Down),
        ];
        if let Some(file) = self.entry() {
            if self.focus_diff {
                keys.push(("y Copy lines", KeyCode::Char('y')));
            }
            if self.focus_diff
                && file.code == 'M'
                && matches!(file.area, Area::Modified | Area::Staged)
            {
                keys.push(("Space Select", KeyCode::Char(' ')));
                keys.push(("Shift+↑↓ Extend", KeyCode::Down));
                if file.area == Area::Staged {
                    keys.push(("s Unstage lines", KeyCode::Char('s')));
                } else {
                    keys.push(("s Stage lines", KeyCode::Char('s')));
                    keys.push(("x Revert lines", KeyCode::Char('x')));
                }
            } else if !self.focus_diff {
                if file.area == Area::Staged {
                    keys.push(("s Unstage file", KeyCode::Char('s')));
                } else {
                    keys.push(("s Stage file", KeyCode::Char('s')));
                }
                if file.area == Area::Modified {
                    keys.push(("x Revert file", KeyCode::Char('x')));
                }
                keys.push(("y Copy path", KeyCode::Char('y')));
                keys.push(("d Delete", KeyCode::Char('d')));
            }
        }
        keys.extend([
            ("m Message", KeyCode::Char('m')),
            ("c Commit", KeyCode::Char('c')),
            ("r Refresh", KeyCode::Char('r')),
            ("q Quit", KeyCode::Char('q')),
        ]);
        keys
    }
    fn reveal_file(&mut self) {
        if let Some(index) = self
            .file_rows()
            .iter()
            .position(|row| *row == Some(self.file))
        {
            let height = self.files_rect.height.saturating_sub(2).max(1) as usize;
            if index < self.file_scroll {
                self.file_scroll = index;
            }
            if index >= self.file_scroll + height {
                self.file_scroll = index + 1 - height;
            }
        }
    }
    fn diff_row_heights(&self) -> Vec<usize> {
        let width = self.diff_rect.width.saturating_sub(2).max(1);
        self.diff
            .as_ref()
            .map(|diff| {
                diff.rows
                    .iter()
                    .map(|row| {
                        Paragraph::new(row.text.as_str())
                            .wrap(Wrap { trim: false })
                            .line_count(width)
                            .max(1)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    fn diff_row_at(&self, visual_row: usize) -> Option<usize> {
        let mut start = 0;
        self.diff_row_heights().iter().position(|height| {
            start += height;
            visual_row < start
        })
    }
    fn scroll_diff(&mut self, down: bool, amount: usize) {
        let count: usize = self.diff_row_heights().iter().sum();
        let visible = self.diff_rect.height.saturating_sub(2) as usize;
        let max = count.saturating_sub(visible);
        self.scroll = if down {
            self.scroll.saturating_add(amount).min(max)
        } else {
            self.scroll.saturating_sub(amount)
        };
    }
    fn scroll_geometry(&self, pane: Pane) -> Option<ScrollGeometry> {
        let (rect, count, position) = match pane {
            Pane::Files => (self.files_rect, self.file_rows().len(), self.file_scroll),
            Pane::Diff => (
                self.diff_rect,
                self.diff_row_heights().iter().sum(),
                self.scroll,
            ),
        };
        let viewport = rect.height.saturating_sub(2) as usize;
        let max_scroll = count.saturating_sub(viewport);
        // The rendered bar has an arrow at either end of the pane's inner height.
        let track_len = rect.height.saturating_sub(4);
        if max_scroll == 0 || track_len == 0 {
            return None;
        }
        let total = (max_scroll + viewport) as f64;
        let start = ((position.min(max_scroll) as f64 * track_len as f64 / total).round() as u16)
            .min(track_len - 1);
        let end =
            (((position.min(max_scroll) + viewport) as f64 * track_len as f64 / total).round()
                as u16)
                .min(track_len);
        Some(ScrollGeometry {
            rect,
            track_top: rect.y + 2,
            track_len,
            thumb_start: start,
            thumb_len: end.saturating_sub(start).max(1),
            max_scroll,
        })
    }
    fn set_scroll(&mut self, pane: Pane, position: usize) {
        if let Some(geometry) = self.scroll_geometry(pane) {
            let position = position.min(geometry.max_scroll);
            match pane {
                Pane::Files => self.file_scroll = position,
                Pane::Diff => self.scroll = position,
            }
        }
    }
    fn drag_scrollbar(&mut self, drag: ScrollDrag, row: u16) {
        if let Some(g) = self.scroll_geometry(drag.pane) {
            let available = g.track_len.saturating_sub(g.thumb_len);
            let start = row
                .saturating_sub(g.track_top)
                .saturating_sub(drag.grab_offset)
                .min(available);
            let position = if available == 0 {
                0
            } else {
                (start as usize * g.max_scroll + available as usize / 2) / available as usize
            };
            self.set_scroll(drag.pane, position);
        }
    }
    fn shortcut_positions(&self, width: u16) -> Vec<(String, KeyCode, u16, u16)> {
        let mut result = Vec::new();
        let (mut x, mut y) = (0u16, 0u16);
        for (label, key) in self.shortcuts() {
            let text = format!(" {label} ");
            let len = text.chars().count() as u16;
            if len > width {
                continue;
            }
            if x + len > width {
                x = 0;
                y += 1;
            }
            if y >= 2 {
                break;
            }
            result.push((text, key, x, y));
            x += len;
        }
        result
    }
    fn move_diff(&mut self, down: bool, extend: bool) {
        let Some(diff) = &self.diff else {
            return;
        };
        if diff.rows.is_empty() {
            return;
        }
        let previous = self.diff_cursor.min(diff.rows.len() - 1);
        self.diff_cursor = if down {
            (previous + 1).min(diff.rows.len() - 1)
        } else {
            previous.saturating_sub(1)
        };
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(previous);
            }
            self.end = Some(self.diff_cursor);
        } else if self.anchor.is_some() {
            self.anchor = None;
            self.end = None;
        }
        let height = self.diff_rect.height.saturating_sub(2).max(1) as usize;
        let heights = self.diff_row_heights();
        let start: usize = heights.iter().take(self.diff_cursor).sum();
        let end = start + heights[self.diff_cursor];
        if start < self.scroll {
            self.scroll = start;
        } else if end > self.scroll + height {
            self.scroll = start.max(end.saturating_sub(height));
        }
    }
    fn run_action(&mut self, action: Action) {
        let Some(file) = self.entry().cloned() else {
            self.notice = "Select a file first".into();
            return;
        };
        if matches!(action, Action::Revert | Action::Delete | Action::RevertFile) {
            let label = match action {
                Action::Revert => "Revert selected lines in",
                Action::Delete => "Delete from disk",
                _ => "Discard all unstaged changes in",
            };
            self.confirm = Some((
                format!("{label} {}?  [y] Yes  [n] Cancel", file.path),
                action,
            ));
            return;
        }
        self.perform(action, &file);
    }
    fn perform(&mut self, action: Action, file: &FileEntry) {
        let result = match action {
            Action::Stage | Action::Unstage | Action::Revert => {
                let op = match action {
                    Action::Stage => Operation::Stage,
                    Action::Unstage => Operation::Unstage,
                    _ => Operation::Revert,
                };
                match &self.diff {
                    Some(d) => self.repo.apply_lines(file, d, &self.selected(), op),
                    None => Err("No diff selected".into()),
                }
            }
            Action::StageFile => self.repo.git(&["add", "--", &file.path], None).map(|_| ()),
            Action::UnstageFile => {
                let has_head = self
                    .repo
                    .git(&["rev-parse", "--verify", "HEAD"], None)
                    .is_ok();
                if has_head {
                    self.repo
                        .git(&["restore", "--staged", "--", &file.path], None)
                } else {
                    self.repo.git(&["rm", "--cached", "--", &file.path], None)
                }
                .map(|_| ())
            }
            Action::RevertFile => self
                .repo
                .git(&["restore", "--worktree", "--", &file.path], None)
                .map(|_| ()),
            Action::Delete => {
                std::fs::remove_file(self.repo.root.join(&file.path)).map_err(|e| e.to_string())
            }
            Action::CopyPath | Action::CopyLines => {
                let content = if matches!(action, Action::CopyPath) {
                    Ok(file.path.clone())
                } else {
                    self.selected_diff_text()
                };
                content.and_then(|content| {
                    let encoded = STANDARD.encode(content.as_bytes());
                    write!(io::stdout(), "\x1b]52;c;{}\x07", encoded)
                        .and_then(|_| io::stdout().flush())
                        .map_err(|e| e.to_string())
                })
            }
        };
        match result {
            Ok(()) => {
                self.notice = if matches!(action, Action::CopyPath) {
                    "Path copied"
                } else if matches!(action, Action::CopyLines) {
                    "Selected lines copied"
                } else {
                    "Done"
                }
                .into();
                if !matches!(action, Action::CopyPath | Action::CopyLines) {
                    if let Err(e) = self.refresh() {
                        self.notice = e;
                    }
                }
            }
            Err(e) => self.notice = format!("Error: {e}"),
        }
    }
    fn menu_items(&self, diff: bool) -> Vec<(String, Action)> {
        let mut v = vec![];
        if let Some(f) = self.entry() {
            if diff {
                v.push(("Copy selected lines".into(), Action::CopyLines));
                if f.code == 'M' {
                    match f.area {
                        Area::Modified => {
                            v.push(("Stage selected lines".into(), Action::Stage));
                            v.push(("Revert selected lines…".into(), Action::Revert));
                        }
                        Area::Staged => v.push(("Unstage selected lines".into(), Action::Unstage)),
                        _ => {}
                    }
                }
            } else {
                match f.area {
                    Area::Modified => {
                        v.push(("Stage file".into(), Action::StageFile));
                        v.push(("Revert file…".into(), Action::RevertFile));
                    }
                    Area::Staged => v.push(("Unstage file".into(), Action::UnstageFile)),
                    Area::Untracked => v.push(("Stage file".into(), Action::StageFile)),
                    Area::Conflict => v.push(("Stage resolved file".into(), Action::StageFile)),
                }
                v.push(("Copy path".into(), Action::CopyPath));
                v.push(("Delete file…".into(), Action::Delete));
            }
        }
        v
    }
    fn key(&mut self, k: KeyEvent) {
        if let Some((_, a)) = self.confirm.take() {
            if matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                if let Some(f) = self.entry().cloned() {
                    self.perform(a, &f)
                }
            }
            return;
        }
        if self.menu.is_some() {
            match k.code {
                KeyCode::Esc => self.menu = None,
                KeyCode::Up => self.menu_cursor = self.menu_cursor.saturating_sub(1),
                KeyCode::Down => {
                    if let Some((_, _, items)) = &self.menu {
                        self.menu_cursor =
                            (self.menu_cursor + 1).min(items.len().saturating_sub(1));
                    }
                }
                KeyCode::Enter => {
                    let action = self
                        .menu
                        .as_ref()
                        .and_then(|(_, _, items)| items.get(self.menu_cursor))
                        .map(|(_, action)| *action);
                    self.menu = None;
                    if let Some(action) = action {
                        self.run_action(action);
                    }
                }
                _ => {}
            }
            return;
        }
        if self.edit_message {
            match k.code {
                KeyCode::Esc => self.edit_message = false,
                KeyCode::Enter => self.edit_message = false,
                KeyCode::Backspace => {
                    self.message.pop();
                }
                KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.message.push(c)
                }
                _ => {}
            }
            return;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            if k.code == KeyCode::Char('c') && self.focus_diff {
                self.run_action(Action::CopyLines);
            }
            return;
        }
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab => self.focus_diff = !self.focus_diff,
            KeyCode::Char(' ') if self.focus_diff => {
                if self.anchor.is_some() {
                    self.anchor = None;
                    self.end = None;
                } else if self.diff.is_some() {
                    self.anchor = Some(self.diff_cursor);
                    self.end = Some(self.diff_cursor);
                }
            }
            KeyCode::Char('r') => {
                if let Err(e) = self.refresh() {
                    self.notice = e
                }
            }
            KeyCode::Char('m') => self.edit_message = true,
            KeyCode::Char('c') => {
                if self.message.trim().is_empty() {
                    self.notice = "Enter a commit message first (m)".into()
                } else if !self.files.iter().any(|f| f.area == Area::Staged) {
                    self.notice = "Nothing staged; choose files or lines first".into()
                } else {
                    match self.repo.git(&["commit", "-m", &self.message], None) {
                        Ok(_) => {
                            self.message.clear();
                            self.notice = "Committed staged changes".into();
                            let _ = self.refresh();
                        }
                        Err(e) => self.notice = e,
                    }
                }
            }
            KeyCode::Char('s') => {
                let a = if self.focus_diff {
                    if self.entry().map(|f| f.area) == Some(Area::Staged) {
                        Action::Unstage
                    } else {
                        Action::Stage
                    }
                } else if self.entry().map(|f| f.area) == Some(Area::Staged) {
                    Action::UnstageFile
                } else {
                    Action::StageFile
                };
                self.run_action(a)
            }
            KeyCode::Char('u') => self.run_action(Action::Unstage),
            KeyCode::Char('x') => self.run_action(if self.focus_diff {
                Action::Revert
            } else {
                Action::RevertFile
            }),
            KeyCode::Char('a') => self.run_action(Action::StageFile),
            KeyCode::Char('d') => self.run_action(Action::Delete),
            KeyCode::Char('y') => self.run_action(if self.focus_diff {
                Action::CopyLines
            } else {
                Action::CopyPath
            }),
            KeyCode::Down | KeyCode::Char('j') if self.focus_diff => {
                self.move_diff(true, k.modifiers.contains(KeyModifiers::SHIFT))
            }
            KeyCode::Up | KeyCode::Char('k') if self.focus_diff => {
                self.move_diff(false, k.modifiers.contains(KeyModifiers::SHIFT))
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.files.is_empty() {
                    self.file = (self.file + 1).min(self.files.len() - 1);
                    self.load_diff();
                    self.reveal_file();
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.file = self.file.saturating_sub(1);
                self.load_diff();
                self.reveal_file();
            }
            KeyCode::PageDown => self.scroll_diff(true, 10),
            KeyCode::PageUp => self.scroll_diff(false, 10),
            _ => {}
        }
    }
    fn mouse(&mut self, m: MouseEvent) {
        if let Some((_, action)) = self.confirm.clone() {
            if m.kind == MouseEventKind::Down(MouseButton::Left) {
                let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));
                let w = width.saturating_sub(8).min(100);
                let x = (width - w) / 2;
                let y = height / 2 - 2;
                if m.row == y + 3 && m.column >= x + 2 && m.column < x + 9 {
                    self.confirm = None;
                    if let Some(file) = self.entry().cloned() {
                        self.perform(action, &file)
                    }
                } else if m.row == y + 3 && m.column >= x + 12 && m.column < x + 21 {
                    self.confirm = None;
                }
            }
            return;
        }
        if let Some((x, y, items)) = self.menu.clone() {
            if m.kind == MouseEventKind::Down(MouseButton::Left) {
                self.menu = None;
                if m.column > x && m.column < x + 29 && m.row > y {
                    let i = (m.row - y - 1) as usize;
                    if let Some((_, a)) = items.get(i) {
                        self.run_action(*a)
                    }
                }
            }
            return;
        }
        if let Some(drag) = self.scroll_drag {
            match m.kind {
                MouseEventKind::Drag(MouseButton::Left) => self.drag_scrollbar(drag, m.row),
                MouseEventKind::Up(MouseButton::Left) => self.scroll_drag = None,
                _ => {}
            }
            return;
        }
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            let footer = self.footer_rect;
            if m.row > footer.y && m.row < footer.bottom() {
                let x = m.column.saturating_sub(footer.x);
                let y = m.row - footer.y - 1;
                if let Some((_, key, _, _)) = self
                    .shortcut_positions(footer.width)
                    .into_iter()
                    .find(|(label, _, left, top)| {
                        *top == y && x >= *left && x < *left + label.chars().count() as u16
                    })
                {
                    self.key(KeyEvent::new(key, KeyModifiers::NONE));
                    return;
                }
            }
            if m.column >= self.commit_rect.x
                && m.column < self.commit_rect.right()
                && m.row >= self.commit_rect.y
                && m.row < self.commit_rect.bottom()
            {
                self.edit_message = true;
                return;
            }
        }
        if matches!(
            m.kind,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Down(MouseButton::Right)
        ) {
            if inside(self.files_rect, m.column, m.row) {
                self.focus_diff = false;
                self.edit_message = false;
            } else if inside(self.diff_rect, m.column, m.row) {
                self.focus_diff = true;
                self.edit_message = false;
            }
        }
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            for pane in [Pane::Files, Pane::Diff] {
                if let Some(g) = self.scroll_geometry(pane) {
                    if m.column == g.rect.right().saturating_sub(1)
                        && m.row > g.rect.y
                        && m.row < g.rect.bottom().saturating_sub(1)
                    {
                        if m.row == g.rect.y + 1 {
                            let position = match pane {
                                Pane::Files => self.file_scroll,
                                Pane::Diff => self.scroll,
                            };
                            self.set_scroll(pane, position.saturating_sub(1));
                        } else if m.row == g.rect.bottom().saturating_sub(2) {
                            let position = match pane {
                                Pane::Files => self.file_scroll,
                                Pane::Diff => self.scroll,
                            };
                            self.set_scroll(pane, position.saturating_add(1));
                        } else {
                            let thumb_top = g.track_top + g.thumb_start;
                            let offset = if m.row >= thumb_top && m.row < thumb_top + g.thumb_len {
                                m.row - thumb_top
                            } else {
                                g.thumb_len / 2
                            };
                            let drag = ScrollDrag {
                                pane,
                                grab_offset: offset,
                            };
                            if !(m.row >= thumb_top && m.row < thumb_top + g.thumb_len) {
                                self.drag_scrollbar(drag, m.row);
                            }
                            self.scroll_drag = Some(drag);
                        }
                        return;
                    }
                }
            }
        }
        if contains(self.files_rect, m.column, m.row) {
            match m.kind {
                MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::Down(MouseButton::Right) => {
                    let n = self.file_scroll + (m.row - self.files_rect.y - 1) as usize;
                    if let Some(Some(index)) = self.file_rows().get(n) {
                        self.file = *index;
                        self.focus_diff = false;
                        self.load_diff();
                        if matches!(m.kind, MouseEventKind::Down(MouseButton::Right)) {
                            self.open_menu(m.column, m.row, false)
                        }
                    }
                }
                MouseEventKind::ScrollDown => {
                    let visible = self.files_rect.height.saturating_sub(2) as usize;
                    self.file_scroll =
                        (self.file_scroll + 3).min(self.file_rows().len().saturating_sub(visible))
                }
                MouseEventKind::ScrollUp => self.file_scroll = self.file_scroll.saturating_sub(3),
                _ => {}
            }
        } else if contains(self.diff_rect, m.column, m.row) {
            let visual_row = self.scroll + (m.row - self.diff_rect.y - 1) as usize;
            let row = self.diff_row_at(visual_row);
            match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    self.focus_diff = true;
                    if let Some(row) = row {
                        self.diff_cursor = row;
                        self.anchor = Some(row);
                        self.end = Some(row);
                        self.dragging = true;
                    }
                }
                MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                    if let Some(row) = row {
                        self.end = Some(row);
                    }
                }
                MouseEventKind::Up(MouseButton::Left) => self.dragging = false,
                MouseEventKind::Down(MouseButton::Right) => {
                    if let Some(row) = row {
                        self.focus_diff = true;
                        self.diff_cursor = row;
                        if self.anchor.is_none() {
                            self.anchor = Some(row);
                            self.end = Some(row)
                        }
                        self.open_menu(m.column, m.row, true)
                    }
                }
                MouseEventKind::ScrollDown => self.scroll_diff(true, 3),
                MouseEventKind::ScrollUp => self.scroll_diff(false, 3),
                _ => {}
            }
        } else if matches!(m.kind, MouseEventKind::Up(MouseButton::Left)) {
            self.dragging = false;
        }
    }
}
fn contains(r: Rect, x: u16, y: u16) -> bool {
    x > r.x && x < r.right().saturating_sub(1) && y > r.y && y < r.bottom().saturating_sub(1)
}
fn inside(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}
fn ui(f: &mut Frame, app: &mut App) {
    let full = f.area();
    let vertical = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(6),
        Constraint::Length(3),
        Constraint::Length(3),
    ])
    .split(full);
    app.footer_rect = vertical[3];
    app.commit_rect = vertical[2];
    let root = format!(" {}  │  {} ", app.repo.root.display(), app.repo.branch());
    f.render_widget(
        Paragraph::new(root)
            .block(Block::bordered().title(" Git Soda "))
            .style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        vertical[0],
    );
    let columns = Layout::horizontal([Constraint::Percentage(30), Constraint::Percentage(70)])
        .split(vertical[1]);
    app.files_rect = columns[0];
    app.diff_rect = columns[1];
    let diff_height = app.diff_rect.height.saturating_sub(2) as usize;
    let diff_length: usize = app.diff_row_heights().iter().sum();
    app.scroll = app.scroll.min(diff_length.saturating_sub(diff_height));
    let entries = app.file_rows();
    let labels: Vec<ListItem> = entries
        .iter()
        .enumerate()
        .map(|(i, entry)| match entry {
            Some(index) => {
                let file = &app.files[*index];
                ListItem::new(Line::from(format!("  {} {}", file.code, file.path))).style(
                    if *index == app.file {
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    },
                )
            }
            None => {
                let file = &app.files[entries[i + 1].unwrap()];
                let (label, color) = match file.area {
                    Area::Staged => ("STAGED", Color::Green),
                    Area::Modified => ("MODIFIED", Color::Yellow),
                    Area::Untracked => ("UNTRACKED", Color::Cyan),
                    Area::Conflict => ("CONFLICT", Color::Red),
                };
                ListItem::new(Line::styled(
                    format!("  {label}"),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ))
            }
        })
        .collect();
    let mut state = ListState::default();
    state.select(None);
    *state.offset_mut() = app.file_scroll;
    f.render_stateful_widget(
        List::new(labels)
            .block(Block::bordered().title(" Files · click / right-click "))
            .highlight_style(
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ "),
        columns[0],
        &mut state,
    );
    app.file_scroll = state.offset();
    if entries.len() > columns[0].height.saturating_sub(2) as usize {
        let mut bar = ScrollbarState::new(
            entries
                .len()
                .saturating_sub(columns[0].height.saturating_sub(2) as usize)
                + 1,
        )
        .viewport_content_length(columns[0].height.saturating_sub(2) as usize)
        .position(app.file_scroll);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            columns[0].inner(Margin {
                vertical: 1,
                horizontal: 0,
            }),
            &mut bar,
        );
    }
    let filename = app
        .entry()
        .map(|x| x.path.as_str())
        .unwrap_or("Select a file");
    let mut rendered: Vec<Line> = Vec::new();
    let heights = app.diff_row_heights();
    let first = app.diff_row_at(app.scroll).unwrap_or(0);
    let offset = app.scroll.saturating_sub(heights.iter().take(first).sum());
    if let Some(diff) = &app.diff {
        let extension = std::path::Path::new(filename)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let syntax = app
            .syntax
            .find_syntax_by_extension(extension)
            .unwrap_or_else(|| app.syntax.find_syntax_plain_text());
        let theme = app
            .themes
            .themes
            .get("base16-ocean.dark")
            .or_else(|| app.themes.themes.values().next());
        let mut highlighter = theme.map(|t| HighlightLines::new(syntax, t));
        let range = app.anchor.zip(app.end).map(|(a, b)| (a.min(b), a.max(b)));
        for (i, row) in diff
            .rows
            .iter()
            .enumerate()
            .skip(first)
            .take(columns[1].height.saturating_sub(2) as usize + 1)
        {
            let selected = range.map(|(a, b)| i >= a && i <= b).unwrap_or(false);
            let prefix = row.text.chars().next().unwrap_or(' ');
            let bg = if selected {
                Color::Rgb(45, 90, 160)
            } else if app.focus_diff && i == app.diff_cursor {
                Color::Rgb(58, 65, 78)
            } else if prefix == '+' {
                Color::Rgb(15, 48, 35)
            } else if prefix == '-' {
                Color::Rgb(59, 28, 34)
            } else {
                Color::Reset
            };
            let mut spans = Vec::new();
            if matches!(prefix, '+' | '-' | ' ')
                && !row.text.starts_with("+++")
                && !row.text.starts_with("---")
            {
                let mark = if prefix == '+' {
                    Color::LightGreen
                } else if prefix == '-' {
                    Color::LightRed
                } else {
                    Color::DarkGray
                };
                spans.push(Span::styled(
                    prefix.to_string(),
                    Style::default()
                        .fg(if selected { Color::White } else { mark })
                        .bg(bg),
                ));
                let code = row.text.get(1..).unwrap_or("");
                if let Some(h) = highlighter.as_mut() {
                    match h.highlight_line(code, &app.syntax) {
                        Ok(parts) => {
                            for (style, text) in parts {
                                let c = style.foreground;
                                spans.push(Span::styled(
                                    text.to_owned(),
                                    Style::default()
                                        .fg(if selected {
                                            Color::White
                                        } else {
                                            Color::Rgb(c.r, c.g, c.b)
                                        })
                                        .bg(bg),
                                ))
                            }
                        }
                        Err(_) => {
                            spans.push(Span::styled(code.to_string(), Style::default().bg(bg)))
                        }
                    }
                } else {
                    spans.push(Span::styled(code.to_string(), Style::default().bg(bg)))
                }
            } else {
                let fg = if row.text.starts_with("@@") {
                    Color::Cyan
                } else {
                    Color::DarkGray
                };
                spans.push(Span::styled(
                    row.text.clone(),
                    Style::default()
                        .fg(if selected { Color::White } else { fg })
                        .bg(bg),
                ))
            }
            rendered.push(Line::from(spans).style(Style::default().bg(bg)));
        }
    }
    f.render_widget(
        Paragraph::new(rendered)
            .wrap(Wrap { trim: false })
            .scroll((offset.min(u16::MAX as usize) as u16, 0))
            .block(Block::bordered().title(format!(
                " Diff · {} · drag to select · right-click ",
                filename
            ))),
        columns[1],
    );
    if app.diff.is_some() {
        let visible = columns[1].height.saturating_sub(2) as usize;
        let count: usize = heights.iter().sum();
        if count > visible {
            let mut bar = ScrollbarState::new(count.saturating_sub(visible) + 1)
                .viewport_content_length(visible)
                .position(app.scroll);
            f.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight),
                columns[1].inner(Margin {
                    vertical: 1,
                    horizontal: 0,
                }),
                &mut bar,
            );
        }
    }
    let prompt = if app.edit_message {
        "Commit message (Enter to finish):"
    } else {
        "Commit message (m to edit, c to commit staged):"
    };
    f.render_widget(
        Paragraph::new(app.message.as_str())
            .block(Block::bordered().title(prompt))
            .style(Style::default().fg(if app.edit_message {
                Color::Yellow
            } else {
                Color::White
            })),
        vertical[2],
    );
    f.render_widget(
        Paragraph::new(app.notice.as_str()).style(Style::default().fg(Color::Gray)),
        Rect::new(vertical[3].x, vertical[3].y, vertical[3].width, 1),
    );
    for (label, _, x, y) in app.shortcut_positions(vertical[3].width) {
        let width = label.chars().count() as u16;
        f.render_widget(
            Paragraph::new(label).style(Style::default().fg(Color::Black).bg(Color::Cyan)),
            Rect::new(vertical[3].x + x, vertical[3].y + 1 + y, width, 1),
        );
    }
    if let Some((x, y, items)) = &app.menu {
        let w = 30u16.min(full.width);
        let h = (items.len() as u16 + 2).min(full.height);
        let rect = Rect::new(
            (*x).min(full.right().saturating_sub(w)),
            (*y).min(full.bottom().saturating_sub(h)),
            w,
            h,
        );
        f.render_widget(Clear, rect);
        f.render_widget(
            List::new(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, (s, _))| {
                        ListItem::new(s.as_str()).style(if i == app.menu_cursor {
                            Style::default().fg(Color::Black).bg(Color::Cyan)
                        } else {
                            Style::default()
                        })
                    })
                    .collect::<Vec<_>>(),
            )
            .block(Block::bordered().title(" Actions "))
            .style(Style::default().bg(Color::Rgb(25, 33, 45)).fg(Color::White)),
            rect,
        );
    }
    if let Some((text, _)) = &app.confirm {
        let w = full.width.saturating_sub(8).min(100);
        let rect = Rect::new(
            full.x + (full.width - w) / 2,
            full.y + full.height / 2 - 2,
            w,
            5,
        );
        f.render_widget(Clear, rect);
        f.render_widget(
            Paragraph::new(format!("{}\n\n [ Yes ]    [ Cancel ]", text))
                .block(Block::bordered().title(" Confirm destructive action "))
                .style(Style::default().fg(Color::Yellow))
                .wrap(Wrap { trim: true }),
            rect,
        );
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let repo = Repo::open(&path).map_err(io::Error::other)?;
    let mut app = App::new(repo).map_err(io::Error::other)?;
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(out))?;
    let result = (|| -> io::Result<()> {
        loop {
            app.poll_changes();
            terminal.draw(|f| ui(f, &mut app))?;
            if app.quit {
                break;
            }
            if event::poll(Duration::from_millis(250))? {
                match event::read()? {
                    Event::Key(k) if k.kind == event::KeyEventKind::Press => app.key(k),
                    Event::Mouse(m) => app.mouse(m),
                    _ => {}
                }
            }
        }
        Ok(())
    })();
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;
    result?;
    Ok(())
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use std::{
        fs,
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };
    #[test]
    fn wrapped_diff_continuation_selects_original_line() {
        let path = std::env::temp_dir().join(format!(
            "git-soda-wrap-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        assert!(Command::new("git")
            .current_dir(&path)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        fs::write(
            path.join("long"),
            format!("{}ENDMARKER\n", "word ".repeat(40)),
        )
        .unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        assert!(app.diff_row_heights()[0] > 1);
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app.diff_rect.x + 2,
            row: app.diff_rect.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.anchor, Some(0));
        app.scroll_diff(true, 1000);
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        let content: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(content.contains("ENDMARKER"));
    }
    #[test]
    fn mouse_drag_selects_lines_and_stages_only_selection() {
        let path = std::env::temp_dir().join(format!(
            "git-soda-ui-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&path)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        fs::write(path.join("a"), "one\nold\nlast\n").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "base"]);
        fs::write(path.join("a"), "one\nnew\nlast\n").unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        assert!(app
            .shortcuts()
            .iter()
            .any(|(label, _)| *label == "s Stage file"));
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(app
            .shortcuts()
            .iter()
            .any(|(label, _)| *label == "s Stage lines"));
        let diff = app.diff.as_ref().unwrap();
        let added = diff.rows.iter().position(|row| row.text == "+new").unwrap();
        let removed = diff.rows.iter().position(|row| row.text == "-old").unwrap();
        app.diff_cursor = removed;
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert_eq!(app.selected(), (removed..=added).collect::<Vec<_>>());
        assert_eq!(app.selected_diff_text().unwrap(), "-old\n+new");
        let mouse = |kind, row| MouseEvent {
            kind,
            column: app.diff_rect.x + 3,
            row: app.diff_rect.y + 1 + row as u16,
            modifiers: KeyModifiers::NONE,
        };
        let down = mouse(MouseEventKind::Down(MouseButton::Left), removed);
        let drag = mouse(MouseEventKind::Drag(MouseButton::Left), added);
        let up = mouse(MouseEventKind::Up(MouseButton::Left), added);
        app.mouse(down);
        app.mouse(drag);
        app.mouse(up);
        assert_eq!(app.selected(), (removed..=added).collect::<Vec<_>>());
        app.run_action(Action::Stage);
        assert_eq!(git(&["show", ":a"]), b"one\nnew\nlast\n");
        fs::write(path.join("new-file"), "untracked\n").unwrap();
        app.last_refresh = Instant::now() - Duration::from_secs(3);
        app.poll_changes();
        assert!(app
            .files
            .iter()
            .any(|file| file.path == "new-file" && file.area == Area::Untracked));
        for i in 0..40 {
            fs::write(path.join(format!("extra-{i}")), "x\n").unwrap();
        }
        app.refresh().unwrap();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: app.files_rect.x + 2,
            row: app.files_rect.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.file_scroll > 0);
        let offset = app.file_scroll;
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        assert_eq!(app.file_scroll, offset);

        // Clicking an empty part of either pane changes keyboard focus.
        let event = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        app.mouse(event(
            MouseEventKind::Down(MouseButton::Left),
            app.files_rect.x + 1,
            app.files_rect.y,
        ));
        assert!(!app.focus_diff);
        app.mouse(event(
            MouseEventKind::Down(MouseButton::Left),
            app.diff_rect.x + 1,
            app.diff_rect.y,
        ));
        assert!(app.focus_diff);

        // Drag the file scrollbar from its thumb to the bottom, even outside the pane.
        app.file_scroll = 0;
        let g = app.scroll_geometry(Pane::Files).unwrap();
        let x = g.rect.right() - 1;
        let start = g.track_top + g.thumb_start;
        app.mouse(event(MouseEventKind::Down(MouseButton::Left), x, start));
        app.mouse(event(
            MouseEventKind::Drag(MouseButton::Left),
            x + 2,
            g.rect.bottom() + 2,
        ));
        app.mouse(event(
            MouseEventKind::Up(MouseButton::Left),
            x + 2,
            g.rect.bottom() + 2,
        ));
        assert_eq!(app.file_scroll, g.max_scroll);
        assert!(!app.focus_diff);
        assert!(app.scroll_drag.is_none());

        // A diff scrollbar moves independently and doesn't select diff lines.
        fs::write(
            path.join("a"),
            (0..100)
                .map(|i| format!("changed {i}\n"))
                .collect::<String>(),
        )
        .unwrap();
        app.refresh().unwrap();
        app.file = app
            .files
            .iter()
            .position(|f| f.path == "a" && f.area == Area::Modified)
            .unwrap();
        app.load_diff();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        let g = app.scroll_geometry(Pane::Diff).unwrap();
        let x = g.rect.right() - 1;
        app.mouse(event(
            MouseEventKind::Down(MouseButton::Left),
            x,
            g.track_top + g.thumb_start,
        ));
        app.mouse(event(
            MouseEventKind::Drag(MouseButton::Left),
            x,
            g.rect.bottom() + 1,
        ));
        app.mouse(event(
            MouseEventKind::Up(MouseButton::Left),
            x,
            g.rect.bottom() + 1,
        ));
        assert_eq!(app.scroll, g.max_scroll);
        assert!(app.focus_diff);
        assert!(app.anchor.is_none());
    }
}
