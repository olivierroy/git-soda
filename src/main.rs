mod git;
mod patch;
mod ui;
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
    cell::RefCell,
    io::{self, Write},
    path::PathBuf,
    rc::Rc,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use syntect::{easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet};
use ui::ui;
use unicode_width::UnicodeWidthStr;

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
    Amend,
}
impl Action {
    fn shortcut(self) -> char {
        match self {
            Self::Stage | Self::Unstage | Self::StageFile | Self::UnstageFile => 's',
            Self::Revert | Self::RevertFile => 'x',
            Self::Delete => 'd',
            Self::CopyPath | Self::CopyLines => 'y',
            Self::Amend => 'A',
        }
    }
    fn key(self) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(self.shortcut()), KeyModifiers::NONE)
    }
}
type Menu = (u16, u16, Vec<(String, Action)>);
#[derive(Clone, Default)]
enum Overlay {
    #[default]
    None,
    Menu(Menu),
    Confirm(String, Action),
    Error(String),
    Help,
}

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

struct CommitWork {
    receiver: Receiver<Result<Vec<u8>, String>>,
    amend: bool,
    started: Instant,
}

#[derive(Clone, Copy)]
enum RefreshPolicy {
    Reset,
    Preserve,
}

#[derive(Default)]
struct CommitEditor {
    message: String,
    message_cursor: usize,
    edit_message: bool,
    edit_body: bool,
    body: String,
    body_cursor: usize,
    amend_message: Option<AmendDraft>,
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn previous_word(text: &str, cursor: usize) -> usize {
    let mut position = cursor;
    for (index, c) in text[..cursor].char_indices().rev() {
        if word_char(c) {
            break;
        }
        position = index;
    }
    for (index, c) in text[..position].char_indices().rev() {
        if !word_char(c) {
            break;
        }
        position = index;
    }
    position
}

fn next_word(text: &str, cursor: usize) -> usize {
    let mut position = cursor;
    for c in text[position..].chars() {
        if !word_char(c) {
            break;
        }
        position += c.len_utf8();
    }
    for c in text[position..].chars() {
        if word_char(c) {
            break;
        }
        position += c.len_utf8();
    }
    position
}

impl CommitEditor {
    fn handle_body_key(&mut self, k: KeyEvent) -> bool {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('b') {
            self.edit_body = !self.edit_body;
            self.body_cursor = self.body.len();
            return true;
        }
        if self.edit_body {
            match k.code {
                KeyCode::Esc => {
                    self.edit_body = false;
                }
                KeyCode::Enter => {
                    self.body.insert(self.body_cursor, '\n');
                    self.body_cursor += 1;
                }
                KeyCode::Char('b') if k.modifiers.contains(KeyModifiers::ALT) => {
                    self.body_cursor = previous_word(&self.body, self.body_cursor);
                }
                KeyCode::Char('f') if k.modifiers.contains(KeyModifiers::ALT) => {
                    self.body_cursor = next_word(&self.body, self.body_cursor);
                }
                KeyCode::Left if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.body_cursor = previous_word(&self.body, self.body_cursor);
                }
                KeyCode::Right if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.body_cursor = next_word(&self.body, self.body_cursor);
                }
                KeyCode::Up if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    let start = self.body[..self.body_cursor]
                        .rfind('\n')
                        .map_or(0, |i| i + 1);
                    self.body_cursor = if start < self.body_cursor {
                        start
                    } else {
                        start
                            .checked_sub(1)
                            .and_then(|i| self.body[..i].rfind('\n').map(|j| j + 1))
                            .unwrap_or(0)
                    };
                }
                KeyCode::Down if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.body_cursor = self.body[self.body_cursor..]
                        .find('\n')
                        .map_or(self.body.len(), |i| self.body_cursor + i + 1);
                }
                KeyCode::Left => {
                    self.body_cursor = self.body[..self.body_cursor]
                        .char_indices()
                        .last()
                        .map_or(0, |(i, _)| i)
                }
                KeyCode::Right => {
                    if let Some(c) = self.body[self.body_cursor..].chars().next() {
                        self.body_cursor += c.len_utf8();
                    }
                }
                KeyCode::Up | KeyCode::Down => {
                    let before = &self.body[..self.body_cursor];
                    let start = before.rfind('\n').map_or(0, |i| i + 1);
                    let column = self.body[start..self.body_cursor].chars().count();
                    let target = if k.code == KeyCode::Up {
                        start
                            .checked_sub(1)
                            .map(|end| (self.body[..end].rfind('\n').map_or(0, |i| i + 1), end))
                    } else {
                        self.body[self.body_cursor..].find('\n').map(|i| {
                            let start = self.body_cursor + i + 1;
                            let end = start
                                + self.body[start..]
                                    .find('\n')
                                    .unwrap_or(self.body.len() - start);
                            (start, end)
                        })
                    };
                    if let Some((start, end)) = target {
                        self.body_cursor = start
                            + self.body[start..end]
                                .char_indices()
                                .nth(column)
                                .map_or(end - start, |(i, _)| i);
                    }
                }
                KeyCode::Home => {
                    self.body_cursor -= self.body[..self.body_cursor]
                        .rsplit_once('\n')
                        .map_or(self.body_cursor, |(_, tail)| tail.len())
                }
                KeyCode::End => {
                    self.body_cursor += self.body[self.body_cursor..]
                        .find('\n')
                        .unwrap_or(self.body.len() - self.body_cursor)
                }
                KeyCode::Backspace if self.body_cursor > 0 => {
                    let previous = self.body[..self.body_cursor]
                        .char_indices()
                        .last()
                        .map_or(0, |(i, _)| i);
                    self.body.drain(previous..self.body_cursor);
                    self.body_cursor = previous;
                }
                KeyCode::Delete if self.body_cursor < self.body.len() => {
                    self.body.remove(self.body_cursor);
                }
                KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.body.insert(self.body_cursor, c);
                    self.body_cursor += c.len_utf8();
                }
                _ => {}
            }
            return true;
        }
        false
    }
    fn handle_subject_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Home => self.message_cursor = 0,
            KeyCode::End => self.message_cursor = self.message.len(),
            KeyCode::Char('b') if k.modifiers.contains(KeyModifiers::ALT) => {
                self.message_cursor = previous_word(&self.message, self.message_cursor);
            }
            KeyCode::Char('f') if k.modifiers.contains(KeyModifiers::ALT) => {
                self.message_cursor = next_word(&self.message, self.message_cursor);
            }
            KeyCode::Left if k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.message_cursor = previous_word(&self.message, self.message_cursor);
            }
            KeyCode::Right if k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.message_cursor = next_word(&self.message, self.message_cursor);
            }
            KeyCode::Left => {
                self.message_cursor = self.message[..self.message_cursor]
                    .char_indices()
                    .last()
                    .map_or(0, |(i, _)| i);
            }
            KeyCode::Right => {
                if let Some(c) = self.message[self.message_cursor..].chars().next() {
                    self.message_cursor += c.len_utf8();
                }
            }
            KeyCode::Backspace if self.message_cursor > 0 => {
                let previous = self.message[..self.message_cursor]
                    .char_indices()
                    .last()
                    .map_or(0, |(i, _)| i);
                self.message.drain(previous..self.message_cursor);
                self.message_cursor = previous;
            }
            KeyCode::Delete if self.message_cursor < self.message.len() => {
                self.message.remove(self.message_cursor);
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.message.insert(self.message_cursor, c);
                self.message_cursor += c.len_utf8();
            }
            _ => {}
        }
    }
}

struct AmendDraft {
    original_subject: String,
    original_body: String,
    draft_subject: String,
    draft_body: String,
}

#[derive(Default)]
struct DiffView {
    diff: Option<Diff>,
    diff_error: Option<String>,
    anchor: Option<usize>,
    end: Option<usize>,
    dragging: bool,
    focus_diff: bool,
    diff_cursor: usize,
    search: String,
    search_edit: bool,
    scroll: usize,
    row_heights: RefCell<Option<(u16, Rc<[usize]>)>>,
}

struct App {
    repo: Repo,
    files: Vec<FileEntry>,
    file: usize,
    filter: String,
    filter_edit: bool,
    diff_view: DiffView,
    scroll_drag: Option<ScrollDrag>,
    divider_dragging: bool,
    file_pane_width: Option<u16>,
    menu_cursor: usize,
    file_scroll: usize,
    files_rect: Rect,
    diff_rect: Rect,
    footer_rect: Rect,
    commit_rect: Rect,
    confirm_rect: Rect,
    overlay: Overlay,
    menu_rect: Rect,
    editor: CommitEditor,
    notice: String,
    error_scroll: u16,
    help_scroll: u16,
    quit: bool,
    syntax: SyntaxSet,
    themes: ThemeSet,
    last_refresh: Instant,
    commit_work: Option<CommitWork>,
}
impl App {
    fn new(repo: Repo) -> Result<Self, String> {
        let mut s = Self {
            repo,
            files: vec![],
            file: 0,
            filter: String::new(),
            filter_edit: false,
            diff_view: DiffView::default(),
            scroll_drag: None,
            divider_dragging: false,
            file_pane_width: None,
            menu_cursor: 0,
            file_scroll: 0,
            files_rect: Rect::default(),
            diff_rect: Rect::default(),
            footer_rect: Rect::default(),
            commit_rect: Rect::default(),
            confirm_rect: Rect::default(),
            overlay: Overlay::None,
            menu_rect: Rect::default(),
            editor: CommitEditor::default(),
            notice: "Select a file, then drag over changed lines. Right-click for actions.".into(),
            error_scroll: 0,
            help_scroll: 0,
            quit: false,
            syntax: SyntaxSet::load_defaults_newlines(),
            themes: ThemeSet::load_defaults(),
            last_refresh: Instant::now(),
            commit_work: None,
        };
        s.refresh()?;
        Ok(s)
    }
    fn show_error(&mut self, message: String) {
        self.notice = format!("Error: {message}");
        self.overlay = Overlay::Error(message);
        self.error_scroll = 0;
    }
    fn entry(&self) -> Option<&FileEntry> {
        self.files.get(self.file).filter(|f| self.matches_filter(f))
    }
    fn matches_filter(&self, file: &FileEntry) -> bool {
        self.filter.is_empty()
            || file
                .path
                .to_lowercase()
                .contains(&self.filter.to_lowercase())
    }
    fn update_filter(&mut self) {
        let old = self.file;
        let previous_diff = self.diff_view.diff.is_some() || self.diff_view.diff_error.is_some();
        if self.entry().is_none() {
            if let Some(i) = self.files.iter().position(|f| self.matches_filter(f)) {
                self.file = i;
            }
        }
        if self.file != old
            || (self.entry().is_none() && previous_diff)
            || (self.entry().is_some() && !previous_diff)
        {
            self.load_diff();
        }
        self.file_scroll = 0;
        self.reveal_file();
    }
    fn file_rows(&self) -> Vec<Option<usize>> {
        let mut out = Vec::new();
        let mut last = None;
        for (i, f) in self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| self.matches_filter(file))
        {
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
        self.overlay = Overlay::Menu((
            x.min(w.saturating_sub(width)),
            y.min(h.saturating_sub(height)),
            items,
        ));
    }
    fn refresh(&mut self) -> Result<(), String> {
        self.refresh_with(RefreshPolicy::Reset)
    }
    fn refresh_with(&mut self, policy: RefreshPolicy) -> Result<(), String> {
        let previous = self.entry().map(|f| (f.path.clone(), f.area));
        let files = self.repo.status()?;
        let diff_changed = if matches!(policy, RefreshPolicy::Preserve) {
            let current = self.entry().and_then(|f| self.repo.diff(f).ok());
            match (&self.diff_view.diff, current) {
                (Some(old), Some(new)) => old.raw != new.raw || old.rows != new.rows,
                (None, None) => false,
                _ => true,
            }
        } else {
            true
        };
        self.last_refresh = Instant::now();
        if matches!(policy, RefreshPolicy::Preserve) && files == self.files && !diff_changed {
            return Ok(());
        }
        let had_selection = self.diff_view.anchor.is_some();
        self.files = files;
        let retained = previous.and_then(|(path, area)| {
            self.files
                .iter()
                .position(|f| f.path == path && f.area == area)
        });
        self.file = retained.unwrap_or(self.file.min(self.files.len().saturating_sub(1)));
        if self.entry().is_none() {
            if let Some(i) = self.files.iter().position(|f| self.matches_filter(f)) {
                self.file = i;
            }
        }
        if matches!(policy, RefreshPolicy::Reset) {
            self.load_diff();
        } else if retained.is_none() {
            self.load_diff();
            self.notice = "Selected file changed; view refreshed".into();
        } else if diff_changed {
            self.load_diff();
            self.notice = if had_selection {
                "Selected diff changed; selection cleared"
            } else {
                "Selected diff changed; view refreshed"
            }
            .into();
        } else {
            self.notice = "Repository changed; review preserved".into();
        }
        if matches!(policy, RefreshPolicy::Preserve) {
            self.reveal_file();
        }
        Ok(())
    }
    fn poll_changes(&mut self) {
        if self.commit_work.is_some() || self.last_refresh.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_refresh = Instant::now();
        if matches!(self.overlay, Overlay::Confirm(..))
            || self.diff_view.dragging
            || self.scroll_drag.is_some()
            || self.divider_dragging
            || matches!(self.overlay, Overlay::Menu(..))
        {
            return;
        }
        if let Err(e) = self.refresh_with(RefreshPolicy::Preserve) {
            self.notice = format!("Refresh failed: {e}");
        }
    }
    fn load_diff(&mut self) {
        self.diff_view.row_heights.get_mut().take();
        self.diff_view.anchor = None;
        self.diff_view.end = None;
        self.diff_view.scroll = 0;
        self.diff_view.diff_cursor = 0;
        self.diff_view.diff_error = None;
        self.diff_view.diff = match self.entry() {
            Some(f) => match self.repo.diff(f) {
                Ok(d) => Some(d),
                Err(e) => {
                    self.notice = e.clone();
                    self.diff_view.diff_error = Some(e);
                    None
                }
            },
            None => None,
        };
    }
    fn selected(&self) -> Vec<usize> {
        match (self.diff_view.anchor, self.diff_view.end) {
            (Some(a), Some(b)) => (a.min(b)..=a.max(b)).collect(),
            _ => vec![],
        }
    }
    fn action_rows(&self) -> Vec<usize> {
        let selected = self.selected();
        if !selected.is_empty() {
            return selected;
        }
        let Some(diff) = &self.diff_view.diff else {
            return vec![];
        };
        let mut hunk = None;
        for (index, row) in diff.rows.iter().enumerate() {
            if row.text.starts_with("@@ ") {
                hunk = Some(hunk.map_or(0, |h| h + 1));
            }
            if index == self.diff_view.diff_cursor {
                break;
            }
        }
        match hunk {
            Some(h) => diff
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| (row.hunk == Some(h)).then_some(i))
                .collect(),
            None => vec![],
        }
    }
    fn selected_diff_text(&self) -> Result<String, String> {
        let diff = self.diff_view.diff.as_ref().ok_or("No diff selected")?;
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
    fn shortcuts(&self) -> Vec<(&'static str, KeyEvent)> {
        if matches!(self.overlay, Overlay::Confirm(..)) {
            return vec![
                (
                    "y Yes",
                    KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
                ),
                (
                    "n Cancel",
                    KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
                ),
            ];
        }
        if matches!(self.overlay, Overlay::Menu(..)) {
            return vec![
                (
                    "↑↓ Navigate",
                    KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                ),
                (
                    "Enter Select",
                    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                ),
                ("Esc Close", KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            ];
        }
        if self.diff_view.search_edit {
            return vec![
                (
                    "Enter Find next",
                    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                ),
                ("Esc Done", KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                (
                    "Backspace Delete",
                    KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                ),
            ];
        }
        if self.filter_edit {
            return vec![
                (
                    "Enter Done",
                    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                ),
                ("Esc Done", KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                (
                    "Backspace Delete",
                    KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                ),
            ];
        }
        if self.editor.edit_message {
            return vec![
                (
                    if self.editor.edit_body {
                        "Enter New line"
                    } else {
                        "Enter Commit"
                    },
                    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                ),
                (
                    "Ctrl+B Switch field",
                    KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
                ),
                ("Esc Close", KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                (
                    "Backspace Delete",
                    KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                ),
            ];
        }
        let mut keys = vec![
            (
                "/ Filter files",
                KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
            ),
            (
                "? All shortcuts",
                KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
            ),
            (
                "Tab Switch pane",
                KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            ),
            ("↑↓ Move", KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        ];
        if let Some(file) = self.entry() {
            if self.diff_view.focus_diff {
                keys.push((
                    "f Find diff",
                    KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
                ));
                keys.push((
                    "] Next hunk",
                    KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE),
                ));
                keys.push(("y Copy lines", Action::CopyPath.key()));
            }
            if self.diff_view.focus_diff
                && ((file.code == 'M' && matches!(file.area, Area::Modified | Area::Staged))
                    || file.area == Area::Untracked)
            {
                keys.push((
                    "Space Select",
                    KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
                ));
                keys.push((
                    "Shift+↑↓ Extend",
                    KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT),
                ));
                if file.area == Area::Staged {
                    keys.push((
                        if self.selected().is_empty() {
                            "s Unstage hunk"
                        } else {
                            "s Unstage lines"
                        },
                        Action::Stage.key(),
                    ));
                } else {
                    keys.push((
                        if self.selected().is_empty() {
                            "s Stage hunk"
                        } else {
                            "s Stage lines"
                        },
                        Action::Stage.key(),
                    ));
                    if file.area == Area::Modified {
                        keys.push((
                            if self.selected().is_empty() {
                                "x Revert hunk"
                            } else {
                                "x Revert lines"
                            },
                            Action::Revert.key(),
                        ));
                    }
                }
            } else if !self.diff_view.focus_diff {
                if file.area == Area::Staged {
                    keys.push(("s Unstage file", Action::Stage.key()));
                } else {
                    keys.push(("s Stage file", Action::Stage.key()));
                }
                if file.area == Area::Modified {
                    keys.push(("x Revert file", Action::Revert.key()));
                }
                keys.push(("y Copy path", Action::CopyPath.key()));
                keys.push(("d Delete", Action::Delete.key()));
            }
        }
        keys.extend([
            (
                "m Message",
                KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE),
            ),
            (
                "c Commit",
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
            ),
            ("A Amend", Action::Amend.key()),
            (
                "r Refresh",
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            ),
            (
                "q Quit",
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            ),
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
    fn diff_row_heights(&self) -> Rc<[usize]> {
        let width = self.diff_rect.width.saturating_sub(2).max(1);
        if let Some((cached_width, heights)) = &*self.diff_view.row_heights.borrow() {
            if *cached_width == width {
                return Rc::clone(heights);
            }
        }
        let heights: Rc<[usize]> = self
            .diff_view
            .diff
            .as_ref()
            .map(|diff| {
                let gutter_width = diff.gutter_width();
                diff.rows
                    .iter()
                    .map(|row| {
                        Paragraph::new(format!("{}{}", row.gutter(gutter_width), row.text))
                            .wrap(Wrap { trim: false })
                            .line_count(width)
                            .max(1)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
            .into();
        *self.diff_view.row_heights.borrow_mut() = Some((width, Rc::clone(&heights)));
        heights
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
        self.diff_view.scroll = if down {
            self.diff_view.scroll.saturating_add(amount).min(max)
        } else {
            self.diff_view.scroll.saturating_sub(amount)
        };
    }
    fn scroll_geometry(&self, pane: Pane) -> Option<ScrollGeometry> {
        let (rect, count, position) = match pane {
            Pane::Files => (self.files_rect, self.file_rows().len(), self.file_scroll),
            Pane::Diff => (
                self.diff_rect,
                self.diff_row_heights().iter().sum(),
                self.diff_view.scroll,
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
                Pane::Diff => self.diff_view.scroll = position,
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
    fn shortcut_positions(&self, width: u16) -> Vec<(String, KeyEvent, u16, u16)> {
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
        let Some(diff) = &self.diff_view.diff else {
            return;
        };
        if diff.rows.is_empty() {
            return;
        }
        let previous = self.diff_view.diff_cursor.min(diff.rows.len() - 1);
        self.diff_view.diff_cursor = if down {
            (previous + 1).min(diff.rows.len() - 1)
        } else {
            previous.saturating_sub(1)
        };
        if extend {
            if self.diff_view.anchor.is_none() {
                self.diff_view.anchor = Some(previous);
            }
            self.diff_view.end = Some(self.diff_view.diff_cursor);
        } else if self.diff_view.anchor.is_some() {
            self.diff_view.anchor = None;
            self.diff_view.end = None;
        }
        self.reveal_diff_cursor();
    }
    fn reveal_diff_cursor(&mut self) {
        let height = self.diff_rect.height.saturating_sub(2).max(1) as usize;
        let heights = self.diff_row_heights();
        if self.diff_view.diff_cursor >= heights.len() {
            return;
        }
        let start: usize = heights.iter().take(self.diff_view.diff_cursor).sum();
        let end = start + heights[self.diff_view.diff_cursor];
        if start < self.diff_view.scroll {
            self.diff_view.scroll = start;
        } else if end > self.diff_view.scroll + height {
            self.diff_view.scroll = start.max(end.saturating_sub(height));
        }
    }
    fn jump_hunk(&mut self, forward: bool) {
        let Some(diff) = &self.diff_view.diff else {
            return;
        };
        let cursor = self.diff_view.diff_cursor;
        let next = if forward {
            diff.rows
                .iter()
                .enumerate()
                .find(|(i, r)| *i > cursor && r.text.starts_with("@@ "))
                .map(|(i, _)| i)
        } else {
            diff.rows
                .iter()
                .enumerate()
                .rev()
                .find(|(i, r)| *i < cursor && r.text.starts_with("@@ "))
                .map(|(i, _)| i)
        };
        if let Some(i) = next {
            self.diff_view.focus_diff = true;
            self.diff_view.diff_cursor = i;
            self.diff_view.anchor = None;
            self.diff_view.end = None;
            self.reveal_diff_cursor();
        } else {
            self.notice = if forward {
                "No next hunk"
            } else {
                "No previous hunk"
            }
            .into();
        }
    }
    fn search_diff(&mut self, forward: bool, include_current: bool) {
        let Some(diff) = &self.diff_view.diff else {
            return;
        };
        if self.diff_view.search.is_empty() || diff.rows.is_empty() {
            return;
        }
        let query = self.diff_view.search.to_lowercase();
        let len = diff.rows.len();
        let start = self.diff_view.diff_cursor.min(len - 1);
        let offset = usize::from(!include_current);
        let found = (offset..len + offset)
            .map(|step| {
                if forward {
                    (start + step) % len
                } else {
                    (start + len - (step % len)) % len
                }
            })
            .find(|&i| diff.rows[i].text.to_lowercase().contains(&query));
        if let Some(i) = found {
            self.diff_view.diff_cursor = i;
            self.diff_view.focus_diff = true;
            self.diff_view.anchor = None;
            self.diff_view.end = None;
            self.reveal_diff_cursor();
        } else {
            self.notice = "No matches in this diff".into();
        }
    }
    fn run_action(&mut self, action: Action) {
        if matches!(action, Action::Amend) {
            if self.editor.amend_message.is_some() {
                if self.editor.message.trim().is_empty() {
                    self.notice = "Enter a commit subject".into();
                    self.editor.message_cursor = self.editor.message.len();
                    self.editor.edit_message = true;
                    return;
                }
                self.overlay =
                    Overlay::Confirm("Amend the last commit with staged changes?".into(), action);
                return;
            }
            match self.repo.git(&["log", "-1", "--format=%B"], None) {
                Ok(bytes) => {
                    let original = String::from_utf8_lossy(&bytes).into_owned();
                    let (subject, body) = original.split_once('\n').unwrap_or((&original, ""));
                    let base = match self
                        .repo
                        .git(&["rev-parse", "--verify", "HEAD^"], None)
                        .or_else(|_| self.repo.git(&["mktree"], Some(b"")))
                    {
                        Ok(base) => String::from_utf8_lossy(&base).trim().to_owned(),
                        Err(e) => {
                            self.notice = format!("Error: {e}");
                            return;
                        }
                    };
                    self.repo.amend_base = Some(base);
                    let draft = std::mem::replace(&mut self.editor.message, subject.to_owned());
                    let original_body = body
                        .strip_prefix('\n')
                        .unwrap_or(body)
                        .trim_end_matches('\n')
                        .to_owned();
                    let draft_body =
                        std::mem::replace(&mut self.editor.body, original_body.clone());
                    self.editor.amend_message = Some(AmendDraft {
                        original_subject: subject.to_owned(),
                        original_body,
                        draft_subject: draft,
                        draft_body,
                    });
                    self.editor.edit_message = false;
                    self.diff_view.focus_diff = false;
                    if let Err(e) = self.refresh() {
                        self.notice = e;
                    }
                }
                Err(_) => self.notice = "No previous commit to amend".into(),
            }
            return;
        }
        let Some(file) = self.entry().cloned() else {
            self.notice = "Select a file first".into();
            return;
        };
        if matches!(action, Action::Revert | Action::Delete | Action::RevertFile) {
            let label = match action {
                Action::Revert if self.selected().is_empty() => "Revert current hunk in",
                Action::Revert => "Revert selected lines in",
                Action::Delete => "Delete from disk",
                _ => "Discard all unstaged changes in",
            };
            self.overlay = Overlay::Confirm(
                format!("{label} {}?  [y] Yes  [n] Cancel", file.path),
                action,
            );
            return;
        }
        self.perform(action, &file);
    }
    fn perform_confirmed(&mut self, action: Action) {
        if matches!(action, Action::Amend) {
            let draft = self
                .editor
                .amend_message
                .take()
                .expect("amend editor state");
            self.repo.amend_base = None;
            let (args, input) = if self.editor.message == draft.original_subject
                && self.editor.body == draft.original_body
            {
                (
                    vec![
                        "commit".into(),
                        "--amend".into(),
                        "--allow-empty".into(),
                        "--no-edit".into(),
                    ],
                    None,
                )
            } else {
                let message = self.commit_text();
                (
                    vec![
                        "commit".into(),
                        "--amend".into(),
                        "--allow-empty".into(),
                        "-F".into(),
                        "-".into(),
                    ],
                    Some(message.into_bytes()),
                )
            };
            self.start_commit(args, input, true);
        } else if let Some(file) = self.entry().cloned() {
            self.perform(action, &file);
        }
    }
    fn cancel_amend(&mut self) {
        if let Some(draft) = self.editor.amend_message.take() {
            self.editor.message = draft.draft_subject;
            self.editor.body = draft.draft_body;
            self.repo.amend_base = None;
            let _ = self.refresh();
        }
    }
    fn commit_text(&self) -> String {
        if self.editor.body.trim().is_empty() {
            self.editor.message.clone()
        } else {
            format!("{}\n\n{}", self.editor.message, self.editor.body)
        }
    }
    fn start_commit(&mut self, args: Vec<String>, input: Option<Vec<u8>>, amend: bool) {
        let repo = Repo {
            root: self.repo.root.clone(),
            amend_base: None,
        };
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let _ = sender.send(repo.git(&args, input.as_deref()));
        });
        self.commit_work = Some(CommitWork {
            receiver,
            amend,
            started: Instant::now(),
        });
    }
    fn poll_commit(&mut self) {
        let Some(work) = &self.commit_work else {
            return;
        };
        let amend = work.amend;
        let result = match work.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("Commit worker stopped unexpectedly".into()),
        };
        self.commit_work = None;
        match result {
            Ok(_) => {
                self.editor.message.clear();
                self.editor.body.clear();
                self.notice = if amend {
                    "Amended last commit"
                } else {
                    "Committed staged changes"
                }
                .into();
                if let Err(e) = self.refresh() {
                    self.notice = e;
                }
            }
            Err(e) => self.show_error(e),
        }
    }
    fn perform(&mut self, action: Action, file: &FileEntry) {
        let line_action = matches!(action, Action::Stage | Action::Unstage | Action::Revert);
        let previous_scroll = self.diff_view.scroll;
        let previous_cursor = self.diff_view.diff_cursor;
        let result = match action {
            Action::Amend => unreachable!("amend is handled separately"),
            Action::Stage | Action::Unstage | Action::Revert => {
                let op = match action {
                    Action::Stage => Operation::Stage,
                    Action::Unstage => Operation::Unstage,
                    _ => Operation::Revert,
                };
                match &self.diff_view.diff {
                    Some(d) => self.repo.apply_lines(file, d, &self.action_rows(), op),
                    None => Err("No diff selected".into()),
                }
            }
            Action::StageFile => self.repo.git(&["add", "--", &file.path], None).map(|_| ()),
            Action::UnstageFile => {
                let has_head = self
                    .repo
                    .git(&["rev-parse", "--verify", "HEAD"], None)
                    .is_ok();
                if let Some(base) = &self.repo.amend_base {
                    self.repo.git(
                        &["restore", "--staged", "--source", base, "--", &file.path],
                        None,
                    )
                } else if has_head {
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
                    } else if line_action
                        && self
                            .entry()
                            .is_some_and(|entry| entry.path == file.path && entry.area == file.area)
                    {
                        let count: usize = self.diff_row_heights().iter().sum();
                        let visible = self.diff_rect.height.saturating_sub(2) as usize;
                        self.diff_view.scroll = previous_scroll.min(count.saturating_sub(visible));
                        self.diff_view.diff_cursor = previous_cursor.min(
                            self.diff_view
                                .diff
                                .as_ref()
                                .map_or(0, |diff| diff.rows.len().saturating_sub(1)),
                        );
                    }
                }
            }
            Err(e) => self.show_error(e),
        }
    }
    fn menu_items(&self, diff: bool) -> Vec<(String, Action)> {
        let mut v = vec![];
        if let Some(f) = self.entry() {
            if diff {
                let selected = !self.selected().is_empty();
                if selected {
                    v.push(("Copy selected lines".into(), Action::CopyLines));
                }
                if f.code == 'M' || f.area == Area::Untracked {
                    match f.area {
                        Area::Modified => {
                            v.push((
                                if selected {
                                    "Stage selected lines"
                                } else {
                                    "Stage current hunk"
                                }
                                .into(),
                                Action::Stage,
                            ));
                            v.push((
                                if selected {
                                    "Revert selected lines…"
                                } else {
                                    "Revert current hunk…"
                                }
                                .into(),
                                Action::Revert,
                            ));
                        }
                        Area::Untracked => v.push((
                            if selected {
                                "Stage selected lines"
                            } else {
                                "Stage current hunk"
                            }
                            .into(),
                            Action::Stage,
                        )),
                        Area::Staged => v.push((
                            if selected {
                                "Unstage selected lines"
                            } else {
                                "Unstage current hunk"
                            }
                            .into(),
                            Action::Unstage,
                        )),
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
        if self.commit_work.is_some() {
            return;
        }
        if matches!(self.overlay, Overlay::Error(..)) {
            match k.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => self.overlay = Overlay::None,
                KeyCode::Down => self.error_scroll = self.error_scroll.saturating_add(1),
                KeyCode::Up => self.error_scroll = self.error_scroll.saturating_sub(1),
                KeyCode::PageDown => self.error_scroll = self.error_scroll.saturating_add(10),
                KeyCode::PageUp => self.error_scroll = self.error_scroll.saturating_sub(10),
                _ => {}
            }
            return;
        }
        if matches!(self.overlay, Overlay::Help) {
            match k.code {
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') => {
                    self.overlay = Overlay::None
                }
                KeyCode::Down => self.help_scroll = self.help_scroll.saturating_add(1),
                KeyCode::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
                _ => {}
            }
            return;
        }
        if let Overlay::Confirm(_, a) = self.overlay.clone() {
            match k.code {
                KeyCode::Char('y' | 'Y') => {
                    self.overlay = Overlay::None;
                    self.perform_confirmed(a);
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    self.overlay = Overlay::None;
                    if matches!(a, Action::Amend) {
                        self.cancel_amend();
                    }
                }
                _ => {}
            }
            return;
        }
        if matches!(self.overlay, Overlay::Menu(..)) {
            match k.code {
                KeyCode::Esc => self.overlay = Overlay::None,
                KeyCode::Up => self.menu_cursor = self.menu_cursor.saturating_sub(1),
                KeyCode::Down => {
                    if let Overlay::Menu((_, _, items)) = &self.overlay {
                        self.menu_cursor =
                            (self.menu_cursor + 1).min(items.len().saturating_sub(1));
                    }
                }
                KeyCode::Enter => {
                    let action = match &self.overlay {
                        Overlay::Menu((_, _, items)) => {
                            items.get(self.menu_cursor).map(|(_, action)| *action)
                        }
                        _ => None,
                    };
                    self.overlay = Overlay::None;
                    if let Some(action) = action {
                        self.run_action(action);
                    }
                }
                _ => {}
            }
            return;
        }
        if self.diff_view.search_edit {
            match k.code {
                KeyCode::Esc => self.diff_view.search_edit = false,
                KeyCode::Enter => {
                    self.search_diff(!k.modifiers.contains(KeyModifiers::SHIFT), false)
                }
                KeyCode::Backspace => {
                    self.diff_view.search.pop();
                    self.search_diff(true, true);
                }
                KeyCode::Char(c)
                    if !k
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.diff_view.search.push(c);
                    self.search_diff(true, true);
                }
                _ => {}
            }
            return;
        }
        if self.filter_edit {
            match k.code {
                KeyCode::Esc | KeyCode::Enter => self.filter_edit = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.update_filter();
                }
                KeyCode::Char(c)
                    if !k
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.filter.push(c);
                    self.update_filter();
                }
                _ => {}
            }
            return;
        }
        if self.editor.edit_message {
            self.edit_key(k);
            return;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            if k.code == KeyCode::Char('f') {
                self.diff_view.search_edit = true;
                self.diff_view.focus_diff = true;
                return;
            }
            if k.code == KeyCode::Char('c') && self.diff_view.focus_diff {
                self.run_action(Action::CopyLines);
            }
            return;
        }
        if let KeyCode::Char(key @ ('s' | 'x' | 'y' | 'd')) = k.code {
            if let Some((_, action)) = self
                .menu_items(self.diff_view.focus_diff)
                .into_iter()
                .find(|(_, action)| action.shortcut() == key)
            {
                self.run_action(action);
                return;
            }
        }
        match k.code {
            KeyCode::Esc if self.editor.amend_message.is_some() => {
                self.cancel_amend();
            }
            KeyCode::Char('f') if self.diff_view.focus_diff => {
                self.diff_view.search_edit = true;
            }
            KeyCode::Char('n') if self.diff_view.focus_diff => self.search_diff(true, false),
            KeyCode::Char('N') if self.diff_view.focus_diff => self.search_diff(false, false),
            KeyCode::Char(']') if self.diff_view.focus_diff => self.jump_hunk(true),
            KeyCode::Char('[') if self.diff_view.focus_diff => self.jump_hunk(false),
            KeyCode::Esc if !self.diff_view.search.is_empty() => self.diff_view.search.clear(),
            KeyCode::Char('/') => {
                self.filter_edit = true;
                self.editor.edit_message = false;
                self.diff_view.focus_diff = false;
            }
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.update_filter();
            }
            KeyCode::Char('?') => {
                self.overlay = Overlay::Help;
                self.help_scroll = 0;
            }
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab => self.diff_view.focus_diff = !self.diff_view.focus_diff,
            KeyCode::Char(' ') if self.diff_view.focus_diff => {
                if self.diff_view.anchor.is_some() {
                    self.diff_view.anchor = None;
                    self.diff_view.end = None;
                } else if self.diff_view.diff.is_some() {
                    self.diff_view.anchor = Some(self.diff_view.diff_cursor);
                    self.diff_view.end = Some(self.diff_view.diff_cursor);
                }
            }
            KeyCode::Char('r') => {
                if let Err(e) = self.refresh() {
                    self.notice = e
                }
            }
            KeyCode::Char('m') => {
                self.editor.edit_body = false;
                self.editor.message_cursor = self.editor.message.len();
                self.editor.edit_message = true;
            }
            KeyCode::Char('A') => self.run_action(Action::Amend),
            KeyCode::Char('c') if self.editor.amend_message.is_some() => {
                self.run_action(Action::Amend)
            }
            KeyCode::Char('c') => {
                if self.editor.message.trim().is_empty() {
                    self.notice = "Enter a commit message first (m)".into()
                } else if !self.files.iter().any(|f| f.area == Area::Staged) {
                    self.notice = "Nothing staged; choose files or lines first".into()
                } else {
                    self.start_commit(
                        vec!["commit".into(), "-F".into(), "-".into()],
                        Some(self.commit_text().into_bytes()),
                        false,
                    );
                }
            }
            KeyCode::Char('s') => {
                let a = if self.diff_view.focus_diff {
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
            KeyCode::Char('x') => self.run_action(if self.diff_view.focus_diff {
                Action::Revert
            } else {
                Action::RevertFile
            }),
            KeyCode::Char('a') => self.run_action(Action::StageFile),
            KeyCode::Char('d') => self.run_action(Action::Delete),
            KeyCode::Char('y') => self.run_action(if self.diff_view.focus_diff {
                Action::CopyLines
            } else {
                Action::CopyPath
            }),
            KeyCode::Down | KeyCode::Char('j') if self.diff_view.focus_diff => {
                self.move_diff(true, k.modifiers.contains(KeyModifiers::SHIFT))
            }
            KeyCode::Up | KeyCode::Char('k') if self.diff_view.focus_diff => {
                self.move_diff(false, k.modifiers.contains(KeyModifiers::SHIFT))
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Up | KeyCode::Char('k') => {
                let visible: Vec<usize> = self.file_rows().into_iter().flatten().collect();
                if let Some(index) = visible.iter().position(|&i| i == self.file) {
                    let next = if matches!(k.code, KeyCode::Down | KeyCode::Char('j')) {
                        (index + 1).min(visible.len() - 1)
                    } else {
                        index.saturating_sub(1)
                    };
                    if visible[next] != self.file {
                        self.file = visible[next];
                        self.load_diff();
                        self.reveal_file();
                    }
                }
            }
            KeyCode::PageDown => self.scroll_diff(true, 10),
            KeyCode::PageUp => self.scroll_diff(false, 10),
            _ => {}
        }
    }
    fn edit_key(&mut self, k: KeyEvent) {
        if self.editor.handle_body_key(k) {
            return;
        }
        match k.code {
            KeyCode::Esc => {
                self.editor.edit_message = false;
                self.cancel_amend();
            }
            KeyCode::Tab if self.editor.amend_message.is_some() => {
                self.editor.edit_message = false;
                self.diff_view.focus_diff = false;
            }
            KeyCode::Enter => {
                if self.editor.message.trim().is_empty() {
                    self.notice = "Enter a commit message first".into();
                } else if self.editor.amend_message.is_some() {
                    self.editor.edit_message = false;
                    self.run_action(Action::Amend);
                } else if !self.files.iter().any(|f| f.area == Area::Staged) {
                    self.notice = "Nothing staged; choose files or lines first".into();
                } else {
                    self.editor.edit_message = false;
                    self.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
                }
            }
            _ => self.editor.handle_subject_key(k),
        }
    }
    fn mouse(&mut self, m: MouseEvent) {
        if self.commit_work.is_some() {
            return;
        }
        if matches!(self.overlay, Overlay::Error(..)) {
            match m.kind {
                MouseEventKind::ScrollDown => {
                    self.error_scroll = self.error_scroll.saturating_add(1)
                }
                MouseEventKind::ScrollUp => self.error_scroll = self.error_scroll.saturating_sub(1),
                MouseEventKind::Down(MouseButton::Left) => self.overlay = Overlay::None,
                _ => {}
            }
            return;
        }
        if matches!(self.overlay, Overlay::Help) {
            match m.kind {
                MouseEventKind::ScrollDown => self.help_scroll = self.help_scroll.saturating_add(1),
                MouseEventKind::ScrollUp => self.help_scroll = self.help_scroll.saturating_sub(1),
                _ => {}
            }
            return;
        }
        if let Overlay::Confirm(_, action) = self.overlay.clone() {
            if m.kind == MouseEventKind::Down(MouseButton::Left) {
                let (yes, cancel) = confirmation_buttons(self.confirm_rect);
                if inside(yes, m.column, m.row) {
                    self.overlay = Overlay::None;
                    self.perform_confirmed(action);
                } else if inside(cancel, m.column, m.row) {
                    self.overlay = Overlay::None;
                    if matches!(action, Action::Amend) {
                        self.cancel_amend();
                    }
                }
            }
            return;
        }
        if let Overlay::Menu((_, _, items)) = self.overlay.clone() {
            let rect = self.menu_rect;
            let item = if m.column > rect.x
                && m.column < rect.right().saturating_sub(1)
                && m.row > rect.y
                && m.row < rect.bottom().saturating_sub(1)
            {
                let i = (m.row - rect.y - 1) as usize;
                (i < items.len()).then_some(i)
            } else {
                None
            };
            if m.kind == MouseEventKind::Moved {
                if let Some(i) = item {
                    self.menu_cursor = i;
                }
            }
            if m.kind == MouseEventKind::Down(MouseButton::Left) {
                self.overlay = Overlay::None;
                if let Some(i) = item {
                    self.run_action(items[i].1);
                }
            }
            return;
        }
        if self.divider_dragging {
            match m.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    self.file_pane_width = Some(m.column.saturating_sub(self.files_rect.x));
                }
                MouseEventKind::Up(MouseButton::Left) => self.divider_dragging = false,
                _ => {}
            }
            return;
        }
        if m.kind == MouseEventKind::Down(MouseButton::Left)
            && self.diff_rect.width > 0
            && m.column == self.diff_rect.x
            && m.row > self.diff_rect.y
            && m.row < self.diff_rect.bottom().saturating_sub(1)
        {
            self.divider_dragging = true;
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
        if m.kind == MouseEventKind::Down(MouseButton::Left)
            && m.row == self.files_rect.y
            && m.column >= self.files_rect.x
            && m.column < self.files_rect.right()
        {
            self.filter_edit = true;
            self.editor.edit_message = false;
            self.diff_view.focus_diff = false;
            return;
        }
        if m.kind == MouseEventKind::Down(MouseButton::Left) && self.filter_edit {
            self.filter_edit = false;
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
                    self.key(key);
                    return;
                }
            }
            if m.column >= self.commit_rect.x
                && m.column < self.commit_rect.right()
                && m.row >= self.commit_rect.y
                && m.row < self.commit_rect.bottom()
            {
                self.editor.message_cursor = self.editor.message.len();
                self.editor.edit_body = m.row >= self.commit_rect.y + 3;
                self.editor.body_cursor = self.editor.body.len();
                self.editor.edit_message = true;
                return;
            }
        }
        if matches!(
            m.kind,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Down(MouseButton::Right)
        ) {
            if inside(self.files_rect, m.column, m.row) {
                self.diff_view.focus_diff = false;
                self.editor.edit_message = false;
            } else if inside(self.diff_rect, m.column, m.row) {
                self.diff_view.focus_diff = true;
                self.editor.edit_message = false;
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
                                Pane::Diff => self.diff_view.scroll,
                            };
                            self.set_scroll(pane, position.saturating_sub(1));
                        } else if m.row == g.rect.bottom().saturating_sub(2) {
                            let position = match pane {
                                Pane::Files => self.file_scroll,
                                Pane::Diff => self.diff_view.scroll,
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
                        self.diff_view.focus_diff = false;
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
            let visual_row = self.diff_view.scroll + (m.row - self.diff_rect.y - 1) as usize;
            let row = self.diff_row_at(visual_row);
            match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    self.diff_view.focus_diff = true;
                    if let Some(row) = row {
                        self.diff_view.diff_cursor = row;
                        self.diff_view.anchor = Some(row);
                        self.diff_view.end = Some(row);
                        self.diff_view.dragging = true;
                    }
                }
                MouseEventKind::Drag(MouseButton::Left) if self.diff_view.dragging => {
                    if let Some(row) = row {
                        self.diff_view.end = Some(row);
                    }
                }
                MouseEventKind::Up(MouseButton::Left) => self.diff_view.dragging = false,
                MouseEventKind::Down(MouseButton::Right) => {
                    if let Some(row) = row {
                        self.diff_view.focus_diff = true;
                        self.diff_view.diff_cursor = row;
                        self.open_menu(m.column, m.row, true)
                    }
                }
                MouseEventKind::ScrollDown => self.scroll_diff(true, 3),
                MouseEventKind::ScrollUp => self.scroll_diff(false, 3),
                _ => {}
            }
        } else if matches!(m.kind, MouseEventKind::Up(MouseButton::Left)) {
            self.diff_view.dragging = false;
        }
    }
}
fn contains(r: Rect, x: u16, y: u16) -> bool {
    x > r.x && x < r.right().saturating_sub(1) && y > r.y && y < r.bottom().saturating_sub(1)
}
fn inside(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}
fn confirmation_buttons(rect: Rect) -> (Rect, Rect) {
    let y = rect.bottom().saturating_sub(2);
    (
        Rect::new(
            rect.x.saturating_add(2),
            y,
            7.min(rect.width.saturating_sub(2)),
            1,
        ),
        Rect::new(
            rect.x.saturating_add(12),
            y,
            12.min(rect.width.saturating_sub(12)),
            1,
        ),
    )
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
            app.poll_commit();
            app.poll_changes();
            terminal.draw(|f| ui(f, &mut app))?;
            if app.quit {
                break;
            }
            if event::poll(Duration::from_millis(120))? {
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
    fn test_path(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }
    fn wait_for_commit(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.commit_work.is_some() && Instant::now() < deadline {
            app.poll_commit();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(app.commit_work.is_none(), "commit did not finish");
    }
    #[test]
    fn filter_navigates_matching_files_and_never_targets_hidden_files() {
        let path = test_path("git-soda-filter");
        assert!(Command::new("git")
            .current_dir(&path)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        for file in ["alpha.txt", "beta.txt", "beta-two.txt"] {
            fs::write(path.join(file), "text\n").unwrap();
        }
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for c in "BETA".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.file_rows().into_iter().flatten().count(), 2);
        assert!(app.entry().unwrap().path.starts_with("beta"));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.entry().unwrap().path, "beta.txt");
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(app
            .files
            .iter()
            .any(|f| f.path == "beta.txt" && f.area == Area::Staged));
        assert!(!app
            .files
            .iter()
            .any(|f| f.path == "alpha.txt" && f.area == Area::Staged));
        app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert!(app.entry().is_none());
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert_eq!(app.notice, "Select a file first");
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.filter.is_empty());
        assert!(app.entry().is_some());
    }
    #[test]
    fn wrapped_heights_are_cached_and_invalidated_for_width_and_diff() {
        let path = test_path("git-soda-wrap-cache");
        assert!(Command::new("git")
            .current_dir(&path)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        fs::write(path.join("a"), format!("{}\n", "words ".repeat(30))).unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        app.diff_rect = Rect::new(0, 0, 30, 20);
        let first = app.diff_row_heights();
        assert!(Rc::ptr_eq(&first, &app.diff_row_heights()));
        app.diff_rect.width = 60;
        let resized = app.diff_row_heights();
        assert!(!Rc::ptr_eq(&first, &resized));
        assert_ne!(first.as_ref(), resized.as_ref());
        fs::write(path.join("a"), "changed\n").unwrap();
        app.refresh().unwrap();
        assert!(!Rc::ptr_eq(&resized, &app.diff_row_heights()));
    }
    #[test]
    fn search_and_hunk_navigation_preserve_row_mapping() {
        let path = test_path("git-soda-review-navigation");
        assert!(Command::new("git")
            .current_dir(&path)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        fs::write(path.join("a"), "first needle\nother\nlast needle\n").unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        for c in "needle".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let first = app.diff_view.diff_cursor;
        assert!(app.diff_view.diff.as_ref().unwrap().rows[first]
            .text
            .contains("first needle"));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let last = app.diff_view.diff_cursor;
        assert!(last > first);
        assert!(app.diff_view.diff.as_ref().unwrap().rows[last]
            .text
            .contains("last needle"));
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT));
        assert_eq!(app.diff_view.diff_cursor, first);
        app.key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
        assert!(
            app.diff_view.diff.as_ref().unwrap().rows[app.diff_view.diff_cursor]
                .text
                .starts_with("@@ ")
        );
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(app
            .files
            .iter()
            .any(|f| f.area == Area::Staged && f.path == "a"));
    }
    #[test]
    fn sidebar_shows_file_counts_and_filtered_section_totals() {
        let path = test_path("git-soda-sidebar-stats");
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .current_dir(&path)
                .args(args)
                .output()
                .unwrap()
                .status
                .success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        fs::write(path.join("a"), "old\n").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "base"]);
        fs::write(path.join("a"), "new\nextra\n").unwrap();
        fs::write(path.join("b"), "new\n").unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        let mut term = Terminal::new(TestBackend::new(100, 25)).unwrap();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        let buffer = term.backend().buffer();
        let row = |y: u16| {
            (app.files_rect.x..app.files_rect.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let header = row(app.files_rect.y + 1);
        let file = row(app.files_rect.y + 2);
        assert!(header.contains("MODIFIED +2 -1"), "{header}");
        assert!(file.contains("+2 -1"), "{file}");
        app.filter = "b".into();
        app.update_filter();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        let buffer = term.backend().buffer();
        let filtered: String = (app.files_rect.x..app.files_rect.right())
            .map(|x| buffer[(x, app.files_rect.y + 1)].symbol())
            .collect();
        assert!(filtered.contains("UNTRACKED +1"), "{filtered}");
    }
    #[test]
    fn dragging_divider_resizes_and_keeps_panes_usable() {
        let path = test_path("git-soda-divider");
        assert!(Command::new("git")
            .current_dir(&path)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        fs::write(path.join("a"), "first\nsecond\n").unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        let mut term = Terminal::new(TestBackend::new(100, 25)).unwrap();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        assert_eq!(app.files_rect.width, 25);
        let row = app.diff_rect.y + app.diff_rect.height / 2;
        let event = |kind, column| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        app.mouse(event(
            MouseEventKind::Down(MouseButton::Left),
            app.diff_rect.x,
        ));
        assert!(app.divider_dragging);
        app.mouse(event(MouseEventKind::Drag(MouseButton::Left), 50));
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        assert_eq!(app.files_rect.width, 50);
        assert_eq!(app.entry().unwrap().path, "a");
        app.mouse(event(MouseEventKind::Drag(MouseButton::Left), 99));
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        assert_eq!(app.files_rect.width, 70);
        assert_eq!(app.diff_rect.width, 30);
        app.mouse(event(MouseEventKind::Drag(MouseButton::Left), 0));
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        assert_eq!(app.files_rect.width, 20);
        app.mouse(event(MouseEventKind::Up(MouseButton::Left), 0));
        assert!(!app.divider_dragging);
        assert!(app.scroll_drag.is_none());
        assert!(app.diff_view.anchor.is_none());
    }
    #[test]
    fn commit_editor_handles_escape_word_navigation_in_both_fields() {
        let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        let mut editor = CommitEditor {
            message: "alpha beta".into(),
            message_cursor: 10,
            body: "first second".into(),
            body_cursor: 12,
            ..CommitEditor::default()
        };
        editor.handle_subject_key(alt('b'));
        assert_eq!(editor.message_cursor, 6);
        editor.handle_subject_key(alt('f'));
        assert_eq!(editor.message_cursor, 10);
        assert_eq!(editor.message, "alpha beta");
        editor.handle_subject_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(editor.message, "alpha betab");
        editor.edit_body = true;
        editor.handle_body_key(alt('b'));
        assert_eq!(editor.body_cursor, 6);
        editor.handle_body_key(alt('f'));
        assert_eq!(editor.body_cursor, 12);
        assert_eq!(editor.body, "first second");
    }
    #[test]
    fn commit_editor_control_arrows_move_by_word_and_line() {
        let mut editor = CommitEditor {
            message: "Fix café, déjà_vu!".into(),
            ..CommitEditor::default()
        };
        let ctrl = |key| KeyEvent::new(key, KeyModifiers::CONTROL);
        editor.message_cursor = editor.message.len();
        editor.handle_subject_key(ctrl(KeyCode::Left));
        assert_eq!(&editor.message[editor.message_cursor..], "déjà_vu!");
        editor.handle_subject_key(ctrl(KeyCode::Left));
        assert_eq!(&editor.message[editor.message_cursor..], "café, déjà_vu!");
        editor.handle_subject_key(ctrl(KeyCode::Right));
        assert_eq!(&editor.message[editor.message_cursor..], "déjà_vu!");
        editor.handle_subject_key(ctrl(KeyCode::Right));
        assert_eq!(editor.message_cursor, editor.message.len());
        editor.handle_subject_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(&editor.message[editor.message_cursor..], "!");
        editor.edit_body = true;
        editor.body = "First café\nSecond word\nThird".into();
        editor.body_cursor = editor.body.len();
        editor.handle_body_key(ctrl(KeyCode::Left));
        assert_eq!(&editor.body[editor.body_cursor..], "Third");
        editor.handle_body_key(ctrl(KeyCode::Up));
        assert_eq!(&editor.body[editor.body_cursor..], "Second word\nThird");
        editor.handle_body_key(ctrl(KeyCode::Down));
        assert_eq!(&editor.body[editor.body_cursor..], "Third");
        editor.body_cursor = 0;
        editor.handle_body_key(ctrl(KeyCode::Left));
        assert_eq!(editor.body_cursor, 0);
        editor.body_cursor = editor.body.len();
        editor.handle_body_key(ctrl(KeyCode::Right));
        assert_eq!(editor.body_cursor, editor.body.len());
    }
    #[test]
    fn confirmation_buttons_remain_separate_from_wrapped_text() {
        let rect = Rect::new(4, 3, 30, 8);
        let (yes, cancel) = confirmation_buttons(rect);
        assert_eq!(yes.y, rect.bottom() - 2);
        assert_eq!(cancel.y, yes.y);
        assert!(yes.right() <= cancel.x);
    }
    #[test]
    fn hovering_menu_item_highlights_that_row() {
        let path = test_path("git-soda-menu");
        assert!(Command::new("git")
            .current_dir(&path)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        app.overlay = Overlay::Menu((
            10,
            5,
            vec![
                ("First".into(), Action::StageFile),
                ("Second".into(), Action::UnstageFile),
            ],
        ));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| ui(frame, &mut app)).unwrap();
        app.mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 12,
            row: 7,
            modifiers: KeyModifiers::NONE,
        });
        terminal.draw(|frame| ui(frame, &mut app)).unwrap();
        assert_eq!(app.menu_cursor, 1);
        assert_eq!(terminal.backend().buffer()[(11, 7)].bg, Color::Cyan);
        assert_ne!(terminal.backend().buffer()[(11, 6)].bg, Color::Cyan);
    }
    #[test]
    fn enter_in_message_box_commits_staged_changes() {
        let path = test_path("git-soda-enter");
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
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        fs::write(path.join("a"), "content\n").unwrap();
        git(&["add", "a"]);
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        app.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        for c in "subject".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        for c in "first".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        for c in "second".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        wait_for_commit(&mut app);
        assert_eq!(
            git(&["log", "-1", "--format=%B"]),
            "subject\n\nfirst\nsecond\n\n"
        );
        assert_eq!(git(&["log", "-1", "--format=%s"]), "subject\n");
        assert!(!app.editor.edit_message);
    }
    #[cfg(unix)]
    #[test]
    fn slow_failing_hook_shows_progress_and_preserves_message() {
        use std::os::unix::fs::PermissionsExt;
        let path = test_path("git-soda-hook");
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .current_dir(&path)
                .args(args)
                .output()
                .unwrap()
                .status
                .success())
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        fs::write(path.join("a"), "content\n").unwrap();
        git(&["add", "a"]);
        let hook = path.join(".git/hooks/pre-commit");
        fs::write(
            &hook,
            "#!/bin/sh\nsleep 0.3\necho hook-failed >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        app.editor.message = "subject".into();
        app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(app.commit_work.is_some());
        app.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(!app.quit);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| ui(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(screen.contains("Committing"));
        wait_for_commit(&mut app);
        assert!(app.notice.contains("hook-failed"));
        assert_eq!(app.editor.message, "subject");
    }
    #[test]
    fn amend_preserves_or_replaces_message_and_includes_staged_changes() {
        let path = test_path("git-soda-amend");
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
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        fs::write(path.join("a"), "before\n").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "subject", "-m", "body"]);
        fs::write(path.join("a"), "after\n").unwrap();
        git(&["add", "a"]);
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        app.run_action(Action::Amend);
        assert!(!app.editor.edit_message);
        assert!(!app.diff_view.focus_diff);
        assert_eq!(app.editor.message, "subject");
        app.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(app.editor.edit_message);
        app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('é'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(app.editor.message, "subject");
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app.files_rect.x + 2,
            row: app.files_rect.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        assert!(!app.editor.edit_message);
        assert!(app.editor.amend_message.is_some());
        app.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(!app.editor.edit_message);
        assert!(app
            .files
            .iter()
            .any(|f| f.area == Area::Staged && f.path == "a"));
        app.run_action(Action::Amend);
        assert!(matches!(app.overlay, Overlay::Confirm(..)));
        app.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::Confirm(..)));
        app.key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT));
        wait_for_commit(&mut app);
        assert_eq!(git(&["show", "HEAD:a"]), "after\n");
        assert_eq!(git(&["log", "-1", "--format=%B"]), "subject\n\nbody\n\n");
        app.run_action(Action::Amend);
        app.editor.message = "replacement".into();
        app.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.overlay, Overlay::Confirm(..)));
        app.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        wait_for_commit(&mut app);
        assert_eq!(
            git(&["log", "-1", "--format=%B"]),
            "replacement\n\nbody\n\n"
        );
        assert_eq!(git(&["log", "-1", "--format=%s"]), "replacement\n");
    }
    #[test]
    fn amend_unstages_previous_commit_lines_into_worktree() {
        let path = test_path("git-soda-amend-edit");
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
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        fs::write(path.join("a"), "old\n").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "base"]);
        fs::write(path.join("a"), "new\n").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "change"]);
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        app.run_action(Action::Amend);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.files[0].area, Area::Staged);
        app.diff_view.diff_cursor = app
            .diff_view
            .diff
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|row| row.text.starts_with("@@ "))
            .unwrap();
        app.run_action(Action::Unstage);
        assert_eq!(app.notice, "Done");
        assert_eq!(git(&["show", ":a"]), "old\n");
        assert_eq!(fs::read_to_string(path.join("a")).unwrap(), "new\n");
        app.run_action(Action::Amend);
        app.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        wait_for_commit(&mut app);
        assert_eq!(git(&["show", "HEAD:a"]), "old\n");
        assert_eq!(fs::read_to_string(path.join("a")).unwrap(), "new\n");
    }
    #[test]
    fn stage_current_hunk_without_selection() {
        let path = test_path("git-soda-hunk");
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
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        let original = (0..30).map(|i| format!("line {i}\n")).collect::<String>();
        fs::write(path.join("a"), &original).unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "base"]);
        let changed = original
            .replace("line 1\n", "first change\n")
            .replace("line 25\n", "second change\n");
        fs::write(path.join("a"), changed).unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        app.diff_view.diff_cursor = app
            .diff_view
            .diff
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|row| row.text.starts_with("@@ "))
            .unwrap();
        app.run_action(Action::Stage);
        let staged = git(&["show", ":a"]);
        assert!(staged.contains("first change"));
        assert!(staged.contains("line 25"));
    }
    #[test]
    fn wrapped_diff_continuation_selects_original_line() {
        let path = test_path("git-soda-wrap");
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
        let row_index = app
            .diff_view
            .diff
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|row| row.text.contains("ENDMARKER"))
            .unwrap();
        let heights = app.diff_row_heights();
        assert!(heights[row_index] > 1);
        app.diff_view.scroll = heights.iter().take(row_index).sum();
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app.diff_rect.x + 2,
            row: app.diff_rect.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.diff_view.anchor, Some(row_index));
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
    fn staging_lines_keeps_diff_scroll_for_same_file() {
        let path = test_path("git-soda-scroll-stage");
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
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        let original: String = (0..100).map(|i| format!("line {i}\n")).collect();
        fs::write(path.join("a"), &original).unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "base"]);
        let changed = original
            .replace("line 10\n", "changed 10\n")
            .replace("line 50\n", "changed 50\n")
            .replace("line 90\n", "changed 90\n");
        fs::write(path.join("a"), changed).unwrap();
        let mut app = App::new(Repo::open(&path).unwrap()).unwrap();
        let mut term = Terminal::new(TestBackend::new(100, 15)).unwrap();
        term.draw(|frame| ui(frame, &mut app)).unwrap();
        let rows = &app.diff_view.diff.as_ref().unwrap().rows;
        let start = rows.iter().position(|row| row.text == "-line 50").unwrap();
        let end = rows
            .iter()
            .position(|row| row.text == "+changed 50")
            .unwrap();
        app.diff_view.anchor = Some(start);
        app.diff_view.end = Some(end);
        app.diff_view.diff_cursor = end;
        app.diff_view.scroll = 10;
        app.run_action(Action::Stage);
        assert_eq!(app.entry().unwrap().area, Area::Modified);
        assert_eq!(app.diff_view.scroll, 10);
        assert!(app.diff_view.anchor.is_none());
        assert!(app
            .diff_view
            .diff
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.text == "+changed 90"));
    }
    #[test]
    fn mouse_drag_selects_lines_and_stages_only_selection() {
        let path = test_path("git-soda-ui");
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
            .any(|(label, _)| *label == "s Stage hunk"));
        let diff = app.diff_view.diff.as_ref().unwrap();
        let added = diff.rows.iter().position(|row| row.text == "+new").unwrap();
        let removed = diff.rows.iter().position(|row| row.text == "-old").unwrap();
        app.diff_view.diff_cursor = removed;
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
        fs::write(path.join("unrelated"), "new\n").unwrap();
        app.last_refresh = Instant::now() - Duration::from_secs(3);
        app.poll_changes();
        assert_eq!(app.selected(), (removed..=added).collect::<Vec<_>>());
        assert_eq!(app.entry().unwrap().path, "a");
        fs::write(path.join("a"), "one\nnewer\nlast\n").unwrap();
        app.last_refresh = Instant::now() - Duration::from_secs(3);
        app.poll_changes();
        assert!(app.selected().is_empty());
        assert!(app.notice.contains("selection cleared"));
        fs::write(path.join("a"), "one\nnew\nlast\n").unwrap();
        app.refresh().unwrap();
        app.diff_view.anchor = Some(removed);
        app.diff_view.end = Some(added);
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
        assert!(!app.diff_view.focus_diff);
        app.mouse(event(
            MouseEventKind::Down(MouseButton::Left),
            app.diff_rect.x + 1,
            app.diff_rect.y,
        ));
        assert!(app.diff_view.focus_diff);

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
        assert!(!app.diff_view.focus_diff);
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
        assert_eq!(app.diff_view.scroll, g.max_scroll);
        assert!(app.diff_view.focus_diff);
        assert!(app.diff_view.anchor.is_none());
    }
}
