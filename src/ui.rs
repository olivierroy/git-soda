use super::*;

pub(super) fn ui(f: &mut Frame, app: &mut App) {
    let full = f.area();
    let vertical = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(6),
        Constraint::Length(6),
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
    let min_file = 20.min(full.width / 2);
    let max_file = full.width.saturating_sub(30).max(min_file);
    let default_width = (full.width / 4)
        .clamp(min_file, max_file)
        .min(40.max(min_file));
    let file_width = app
        .file_pane_width
        .unwrap_or(default_width)
        .clamp(min_file, max_file);
    let columns =
        Layout::horizontal([Constraint::Length(file_width), Constraint::Min(0)]).split(vertical[1]);
    app.files_rect = columns[0];
    app.diff_rect = columns[1];
    let diff_height = app.diff_rect.height.saturating_sub(2) as usize;
    let diff_length: usize = app.diff_row_heights().iter().sum();
    app.diff_view.scroll = app
        .diff_view
        .scroll
        .min(diff_length.saturating_sub(diff_height));
    render_files(f, app, columns[0]);
    render_diff(f, app, columns[1]);
    if columns[1].height > 2 && columns[1].width > 0 {
        f.render_widget(
            Paragraph::new("↔").style(Style::default().fg(Color::Cyan)),
            Rect::new(columns[1].x, columns[1].y + columns[1].height / 2, 1, 1),
        );
    }
    render_editor(f, app, vertical[2]);
    render_footer(f, app, vertical[3]);
    render_overlays(f, app, full);
}

fn truncate_path(path: &str, width: usize) -> String {
    if UnicodeWidthStr::width(path) <= width {
        return path.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut result = String::new();
    let mut used = 0;
    for c in path.chars() {
        let char_width = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + char_width > width - 1 {
            break;
        }
        result.push(c);
        used += char_width;
    }
    result.push('…');
    result
}

fn render_files(f: &mut Frame, app: &mut App, area: Rect) {
    let entries = app.file_rows();
    let mut labels: Vec<ListItem> = entries
        .iter()
        .enumerate()
        .map(|(i, entry)| match entry {
            Some(index) => {
                let file = &app.files[*index];
                let selected = *index == app.file;
                let base = if selected {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                let stats = file.stats.unwrap_or_default();
                let added = if stats.additions > 0 {
                    format!("+{}", stats.additions)
                } else {
                    String::new()
                };
                let deleted = if stats.deletions > 0 {
                    format!("-{}", stats.deletions)
                } else {
                    String::new()
                };
                let stats_width = added.len()
                    + deleted.len()
                    + usize::from(!added.is_empty() && !deleted.is_empty());
                let content_width = area.width.saturating_sub(2) as usize;
                let prefix = format!("  {} ", file.code);
                let name_width = content_width
                    .saturating_sub(prefix.len() + stats_width + usize::from(stats_width > 0));
                let name = truncate_path(&file.path, name_width);
                let used = prefix.len() + UnicodeWidthStr::width(name.as_str()) + stats_width;
                let gap = content_width.saturating_sub(used);
                let add_color = if selected {
                    Color::Rgb(0, 65, 35)
                } else {
                    Color::LightGreen
                };
                let delete_color = if selected {
                    Color::Rgb(100, 0, 20)
                } else {
                    Color::LightRed
                };
                let mut spans = vec![
                    Span::raw(prefix),
                    Span::raw(name),
                    Span::raw(" ".repeat(gap)),
                ];
                let both = !added.is_empty() && !deleted.is_empty();
                if !added.is_empty() {
                    spans.push(Span::styled(added, base.fg(add_color)));
                }
                if both {
                    spans.push(Span::raw(" "));
                }
                if !deleted.is_empty() {
                    spans.push(Span::styled(deleted, base.fg(delete_color)));
                }
                ListItem::new(Line::from(spans)).style(base)
            }
            None => {
                let file = &app.files[entries[i + 1].unwrap()];
                let (label, color) = match file.area {
                    Area::Staged => ("STAGED", Color::Green),
                    Area::Modified => ("MODIFIED", Color::Yellow),
                    Area::Untracked => ("UNTRACKED", Color::Cyan),
                    Area::Conflict => ("CONFLICT", Color::Red),
                };
                let (additions, deletions) = entries
                    .iter()
                    .flatten()
                    .map(|index| &app.files[*index])
                    .filter(|entry| entry.area == file.area)
                    .filter_map(|entry| entry.stats)
                    .fold((0usize, 0usize), |(a, d), stats| {
                        (a + stats.additions, d + stats.deletions)
                    });
                let mut spans = vec![Span::styled(
                    format!("  {label}"),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                )];
                if additions > 0 {
                    spans.push(Span::styled(
                        format!(" +{additions}"),
                        Style::default().fg(Color::LightGreen),
                    ));
                }
                if deletions > 0 {
                    spans.push(Span::styled(
                        format!(" -{deletions}"),
                        Style::default().fg(Color::LightRed),
                    ));
                }
                ListItem::new(Line::from(spans))
            }
        })
        .collect();
    if labels.is_empty() && !app.filter.is_empty() {
        labels.push(ListItem::new("  No matching files"));
    }
    let mut state = ListState::default();
    state.select(None);
    *state.offset_mut() = app.file_scroll;
    f.render_stateful_widget(
        List::new(labels)
            .block(
                Block::bordered()
                    .title(if app.filter.is_empty() && !app.filter_edit {
                        " Files · / filter ".to_string()
                    } else {
                        format!(
                            " Filter: {}{} ",
                            app.filter,
                            if app.filter_edit {
                                "_"
                            } else {
                                " · Esc clear"
                            }
                        )
                    })
                    .border_style(Style::default().fg(
                        if !app.diff_view.focus_diff && !app.editor.edit_message {
                            Color::Cyan
                        } else {
                            Color::DarkGray
                        },
                    )),
            )
            .highlight_style(
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ "),
        area,
        &mut state,
    );
    app.file_scroll = state.offset();
    if entries.len() > area.height.saturating_sub(2) as usize {
        let mut bar = ScrollbarState::new(
            entries
                .len()
                .saturating_sub(area.height.saturating_sub(2) as usize)
                + 1,
        )
        .viewport_content_length(area.height.saturating_sub(2) as usize)
        .position(app.file_scroll);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            area.inner(Margin {
                vertical: 1,
                horizontal: 0,
            }),
            &mut bar,
        );
    }
}

fn render_diff(f: &mut Frame, app: &mut App, area: Rect) {
    let filename = app
        .entry()
        .map(|x| x.path.as_str())
        .unwrap_or("Select a file");
    let mut rendered: Vec<Line> = Vec::new();
    let heights = app.diff_row_heights();
    let first = app.diff_row_at(app.diff_view.scroll).unwrap_or(0);
    let offset = app
        .diff_view
        .scroll
        .saturating_sub(heights.iter().take(first).sum());
    if let Some(diff) = &app.diff_view.diff {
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
        let gutter_width = diff.gutter_width();
        let range = app
            .diff_view
            .anchor
            .zip(app.diff_view.end)
            .map(|(a, b)| (a.min(b), a.max(b)));
        for (i, row) in diff
            .rows
            .iter()
            .enumerate()
            .skip(first)
            .take(area.height.saturating_sub(2) as usize + 1)
        {
            let selected = range.map(|(a, b)| i >= a && i <= b).unwrap_or(false);
            let prefix = row.text.chars().next().unwrap_or(' ');
            let bg = if selected {
                Color::Rgb(45, 90, 160)
            } else if app.diff_view.focus_diff && i == app.diff_view.diff_cursor {
                Color::Rgb(58, 65, 78)
            } else if !app.diff_view.search.is_empty()
                && row
                    .text
                    .to_lowercase()
                    .contains(&app.diff_view.search.to_lowercase())
            {
                Color::Rgb(75, 65, 30)
            } else if prefix == '+' {
                Color::Rgb(15, 48, 35)
            } else if prefix == '-' {
                Color::Rgb(59, 28, 34)
            } else {
                Color::Reset
            };
            let mut spans = vec![Span::styled(
                row.gutter(gutter_width),
                Style::default()
                    .fg(if selected {
                        Color::White
                    } else {
                        Color::DarkGray
                    })
                    .bg(bg),
            )];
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
    if app.diff_view.diff.is_none() && app.entry().is_some() {
        rendered.push(Line::from(
            app.diff_view
                .diff_error
                .as_deref()
                .unwrap_or("Diff unavailable"),
        ));
        rendered.push(Line::from(
            "Use the file actions to stage, unstage or revert when available.",
        ));
    } else if let Some(diff) = &app.diff_view.diff {
        if diff.raw.contains("Binary files ") {
            rendered.push(Line::from(
                "Binary change: line actions are unavailable. Use whole-file actions.",
            ));
        } else if app
            .entry()
            .is_some_and(|file| matches!(file.code, 'R' | 'C'))
        {
            rendered.push(Line::from("Rename or copy: use whole-file actions."));
        }
    }
    f.render_widget(
        Paragraph::new(rendered)
            .wrap(Wrap { trim: false })
            .scroll((offset.min(u16::MAX as usize) as u16, 0))
            .block(
                Block::bordered()
                    .title(
                        if app.diff_view.search_edit || !app.diff_view.search.is_empty() {
                            format!(
                                " Find: {}{} · Enter next · Esc {} ",
                                app.diff_view.search,
                                if app.diff_view.search_edit { "_" } else { "" },
                                if app.diff_view.search_edit {
                                    "done"
                                } else {
                                    "clear"
                                }
                            )
                        } else {
                            let stats = app
                                .diff_view
                                .diff
                                .as_ref()
                                .map(|diff| format!("  +{} -{}", diff.additions, diff.deletions))
                                .unwrap_or_default();
                            format!(" Diff · {}{} · f find · [ ] hunks ", filename, stats)
                        },
                    )
                    .border_style(Style::default().fg(
                        if app.diff_view.focus_diff && !app.editor.edit_message {
                            Color::Cyan
                        } else {
                            Color::DarkGray
                        },
                    )),
            ),
        area,
    );
    if app.diff_view.diff.is_some() {
        let visible = area.height.saturating_sub(2) as usize;
        let count: usize = heights.iter().sum();
        if count > visible {
            let mut bar = ScrollbarState::new(count.saturating_sub(visible) + 1)
                .viewport_content_length(visible)
                .position(app.diff_view.scroll);
            f.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight),
                area.inner(Margin {
                    vertical: 1,
                    horizontal: 0,
                }),
                &mut bar,
            );
        }
    }
}

fn render_editor(f: &mut Frame, app: &mut App, area: Rect) {
    let fields = Layout::vertical([Constraint::Length(3), Constraint::Min(3)]).split(area);
    let prompt = if app.editor.edit_message {
        " Subject · Enter commit · Ctrl+B body "
    } else {
        " Commit subject · m edit · c commit "
    };
    let message_width = fields[0].width.saturating_sub(2) as usize;
    let cursor_width = UnicodeWidthStr::width(
        &app.editor.message[..app.editor.message_cursor.min(app.editor.message.len())],
    );
    let message_scroll = cursor_width.saturating_sub(message_width.saturating_sub(1));
    f.render_widget(
        Paragraph::new(app.editor.message.as_str())
            .scroll((0, message_scroll.min(u16::MAX as usize) as u16))
            .block(Block::bordered().title(prompt))
            .style(
                Style::default().fg(if app.editor.edit_message && !app.editor.edit_body {
                    Color::Yellow
                } else {
                    Color::White
                }),
            ),
        fields[0],
    );
    let body_before = &app.editor.body[..app.editor.body_cursor.min(app.editor.body.len())];
    let body_row = body_before.bytes().filter(|b| *b == b'\n').count();
    let body_col = UnicodeWidthStr::width(body_before.rsplit('\n').next().unwrap_or(""));
    let body_height = fields[1].height.saturating_sub(2) as usize;
    let body_scroll = body_row.saturating_sub(body_height.saturating_sub(1));
    let body_xscroll = body_col.saturating_sub(fields[1].width.saturating_sub(3) as usize);
    f.render_widget(
        Paragraph::new(app.editor.body.as_str())
            .scroll((body_scroll as u16, body_xscroll as u16))
            .block(Block::bordered().title(" Body · Ctrl+B edit / subject · Enter new line "))
            .style(
                Style::default().fg(if app.editor.edit_message && app.editor.edit_body {
                    Color::Yellow
                } else {
                    Color::White
                }),
            ),
        fields[1],
    );
    if app.editor.edit_message && matches!(app.overlay, Overlay::None) {
        if app.editor.edit_body && fields[1].height > 2 && fields[1].width > 2 {
            f.set_cursor_position((
                fields[1].x + 1 + (body_col - body_xscroll) as u16,
                fields[1].y + 1 + (body_row - body_scroll) as u16,
            ));
        } else if !app.editor.edit_body && message_width > 0 && fields[0].height > 2 {
            f.set_cursor_position((
                fields[0].x + 1 + (cursor_width - message_scroll) as u16,
                fields[0].y + 1,
            ));
        }
    }
}

fn render_footer(f: &mut Frame, app: &mut App, area: Rect) {
    let notice = if let Some(work) = &app.commit_work {
        let spinner =
            ['|', '/', '-', '\\'][(work.started.elapsed().as_millis() / 120 % 4) as usize];
        format!(
            "{spinner} {}… Git hooks may take a moment",
            if work.amend {
                "Amending commit"
            } else {
                "Committing"
            }
        )
    } else {
        app.notice.clone()
    };
    f.render_widget(
        Paragraph::new(notice).style(Style::default().fg(Color::Gray)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    for (label, _, x, y) in app.shortcut_positions(area.width) {
        let width = label.chars().count() as u16;
        f.render_widget(
            Paragraph::new(label).style(Style::default().fg(Color::Black).bg(Color::Cyan)),
            Rect::new(area.x + x, area.y + 1 + y, width, 1),
        );
    }
}

fn render_overlays(f: &mut Frame, app: &mut App, full: Rect) {
    if let Overlay::Menu((x, y, items)) = &app.overlay {
        let w = 30u16.min(full.width);
        let h = (items.len() as u16 + 2).min(full.height);
        let rect = Rect::new(
            (*x).min(full.right().saturating_sub(w)),
            (*y).min(full.bottom().saturating_sub(h)),
            w,
            h,
        );
        app.menu_rect = rect;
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
    if let Overlay::Confirm(text, _) = &app.overlay {
        let w = full.width.saturating_sub(2).min(100);
        let inner = w.saturating_sub(2).max(1);
        let lines = Paragraph::new(text.as_str())
            .wrap(Wrap { trim: true })
            .line_count(inner) as u16;
        let h = (lines.saturating_add(4)).min(full.height);
        let rect = Rect::new(
            full.x + (full.width - w) / 2,
            full.y + (full.height - h) / 2,
            w,
            h,
        );
        app.confirm_rect = rect;
        f.render_widget(Clear, rect);
        f.render_widget(
            Block::bordered()
                .title(" Confirm · y / n / Esc ")
                .style(Style::default().fg(Color::Yellow)),
            rect,
        );
        let content = Rect::new(
            rect.x.saturating_add(1),
            rect.y.saturating_add(1),
            rect.width.saturating_sub(2),
            rect.height.saturating_sub(4),
        );
        f.render_widget(
            Paragraph::new(text.as_str()).wrap(Wrap { trim: true }),
            content,
        );
        let (yes, cancel) = confirmation_buttons(rect);
        f.render_widget(
            Paragraph::new("[y Yes]").style(Style::default().fg(Color::Black).bg(Color::Yellow)),
            yes,
        );
        f.render_widget(
            Paragraph::new("[n Cancel] ")
                .style(Style::default().fg(Color::Black).bg(Color::Yellow)),
            cancel,
        );
    }
    if let Overlay::Error(error) = &app.overlay {
        let w = full.width.saturating_sub(2).min(100);
        let h = full.height.saturating_sub(2).min(16);
        let rect = Rect::new(
            full.x + (full.width - w) / 2,
            full.y + (full.height - h) / 2,
            w,
            h,
        );
        let paragraph = Paragraph::new(error.as_str()).wrap(Wrap { trim: false });
        let count = paragraph.line_count(w.saturating_sub(2).max(1));
        app.error_scroll = app
            .error_scroll
            .min(count.saturating_sub(h.saturating_sub(2) as usize) as u16);
        f.render_widget(Clear, rect);
        f.render_widget(
            paragraph.scroll((app.error_scroll, 0)).block(
                Block::bordered()
                    .title(" Error · ↑↓ scroll · Esc close ")
                    .style(Style::default().fg(Color::Yellow)),
            ),
            rect,
        );
    }
    if matches!(app.overlay, Overlay::Help) {
        let w = full.width.saturating_sub(2).min(70);
        let h = full.height.saturating_sub(2).min(21);
        let rect = Rect::new(
            full.x + (full.width - w) / 2,
            full.y + (full.height - h) / 2,
            w,
            h,
        );
        let lines = [
            String::from("GLOBAL"),
            String::from("?       Open / close shortcuts"),
            String::from("Tab     Switch files / diff"),
            String::from("m       Edit commit subject"),
            String::from("Ctrl+← / →  Move by word in commit message"),
            String::from("Ctrl+↑ / ↓  Move between body lines"),
            String::from("Ctrl+B  Switch between subject and body while editing"),
            String::from("Body: Enter adds a line; Ctrl+B returns to subject"),
            String::from("c       Commit staged changes"),
            format!("{}       Amend last commit", Action::Amend.shortcut()),
            String::from("r       Refresh     q   Quit"),
            String::from(""),
            String::from("FILES"),
            String::from("/       Filter files; Enter finish; Esc clear"),
            String::from("↑ / ↓   Move selection (also j / k)"),
            format!(
                "{}       Stage / unstage file",
                Action::StageFile.shortcut()
            ),
            format!(
                "{}       Revert file     {}   Delete file",
                Action::RevertFile.shortcut(),
                Action::Delete.shortcut()
            ),
            format!("{}       Copy path", Action::CopyPath.shortcut()),
            String::from(""),
            String::from("DIFF"),
            String::from("↑ / ↓   Move cursor (also j / k)"),
            String::from("f / Ctrl+F   Find in current diff"),
            String::from("n / N   Next / previous match; Esc clears"),
            String::from("[ / ]   Previous / next hunk"),
            String::from("Space   Select / clear line"),
            String::from("Shift+↑ / ↓  Extend selection"),
            format!(
                "{}       Stage / unstage selection or hunk",
                Action::Stage.shortcut()
            ),
            format!(
                "{}       Revert selection or hunk",
                Action::Revert.shortcut()
            ),
            format!(
                "{} / Ctrl+C   Copy selected lines",
                Action::CopyLines.shortcut()
            ),
            String::from("PgUp / PgDn  Scroll diff"),
            String::from(""),
            String::from("Mouse: drag ↔ to resize the file pane."),
            String::from("Mouse: click a file, drag to select, right-click for actions."),
            String::from("↑ / ↓ or mouse wheel scroll this help · Esc closes"),
        ];
        let max_scroll = lines.len().saturating_sub(h.saturating_sub(2) as usize) as u16;
        app.help_scroll = app.help_scroll.min(max_scroll);
        let help = lines.join("\n");
        f.render_widget(Clear, rect);
        f.render_widget(
            Paragraph::new(help)
                .scroll((app.help_scroll, 0))
                .block(Block::bordered().title(" Keyboard shortcuts · Esc close ")),
            rect,
        );
    }
}
