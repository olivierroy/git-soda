use crate::git::Hunk;

pub(super) fn partial_patch(h: &Hunk, selected: &[usize], reverse: bool) -> Result<String, String> {
    let first = h.lines.first().ok_or("Missing hunk header")?;
    let parts: Vec<_> = first.split_whitespace().collect();
    if parts.len() < 3 {
        return Err("Invalid hunk header".into());
    }
    let start = parts[if reverse { 2 } else { 1 }]
        .trim_start_matches(['-', '+'])
        .split(',')
        .next()
        .ok_or("Invalid hunk start")?
        .parse::<usize>()
        .map_err(|_| "Invalid hunk start")?;
    let mut old = 0usize;
    let mut new = 0usize;
    let mut body = Vec::new();
    let mut marker_state: Option<(bool, char)> = None;
    for (i, line) in h.lines.iter().enumerate().skip(1) {
        let Some(first) = line.chars().next() else {
            return Err("Malformed diff line".into());
        };
        if first == '\\' {
            if let Some((emitted, prefix)) = marker_state {
                if emitted {
                    if prefix == ' '
                        && h.lines
                            .get(i.wrapping_sub(1))
                            .is_some_and(|previous| !previous.starts_with(' '))
                    {
                        return Err("Select both sides of the missing-final-newline change".into());
                    }
                    body.push(line.clone());
                }
            }
            continue;
        }
        let kind = if reverse {
            match first {
                '+' => '-',
                '-' => '+',
                x => x,
            }
        } else {
            first
        };
        let text = &line[first.len_utf8()..];
        marker_state = Some((false, kind));
        if kind == ' ' || (kind == '-' && !selected.contains(&i)) {
            marker_state = Some((true, ' '));
            body.push(format!(" {text}"));
            old += 1;
            new += 1;
        } else if selected.contains(&i) {
            if kind != '+' && kind != '-' {
                return Err("Invalid selected line".into());
            }
            marker_state = Some((true, kind));
            body.push(format!("{kind}{text}"));
            if kind == '-' {
                old += 1
            } else {
                new += 1
            }
        }
    }
    Ok(format!(
        "{}\n@@ -{start},{old} +{start},{new} @@\n{}\n",
        h.header.join("\n"),
        body.join("\n")
    ))
}
