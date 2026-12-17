use crate::patch::partial_patch;
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Area {
    Staged,
    Modified,
    Untracked,
    Conflict,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub area: Area,
    pub code: char,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub text: String,
    pub hunk: Option<usize>,
    pub line: Option<usize>,
}
#[derive(Clone, Debug)]
pub struct Hunk {
    pub header: Vec<String>,
    pub lines: Vec<String>,
}
#[derive(Clone, Debug)]
pub struct Diff {
    pub raw: String,
    pub rows: Vec<DiffLine>,
    pub hunks: Vec<Hunk>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Stage,
    Unstage,
    Revert,
}

pub struct Repo {
    pub root: PathBuf,
    pub amend_base: Option<String>,
}
impl Repo {
    pub fn open(path: &Path) -> Result<Self, String> {
        let output = Command::new("git")
            .current_dir(path)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err("Not inside a Git repository".into());
        }
        Ok(Self {
            root: PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()),
            amend_base: None,
        })
    }
    pub fn git(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let mut child = Command::new("git")
            .current_dir(&self.root)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        if let Some(data) = input {
            child
                .stdin
                .take()
                .ok_or("Could not open Git stdin")?
                .write_all(data)
                .map_err(|e| e.to_string())?;
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }
    pub fn branch(&self) -> String {
        self.git(&["branch", "--show-current"], None)
            .map(|x| String::from_utf8_lossy(&x).trim().to_string())
            .unwrap_or_default()
    }
    pub fn status(&self) -> Result<Vec<FileEntry>, String> {
        let output = self.git(
            &[
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
            ],
            None,
        )?;
        let mut tokens = output.split(|b| *b == 0).filter(|x| !x.is_empty());
        let mut entries = Vec::new();
        while let Some(item) = tokens.next() {
            if item.len() < 4 {
                continue;
            }
            let x = item[0] as char;
            let y = item[1] as char;
            let path = String::from_utf8(item[3..].to_vec())
                .map_err(|_| "A file path is not valid UTF-8")?;
            if x == '?' {
                entries.push(FileEntry {
                    path,
                    area: Area::Untracked,
                    code: '?',
                });
                continue;
            }
            if x == 'R' || x == 'C' || y == 'R' || y == 'C' {
                tokens.next();
            }
            if matches!((x, y), ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')) {
                entries.push(FileEntry {
                    path,
                    area: Area::Conflict,
                    code: 'U',
                });
                continue;
            }
            if x != ' ' {
                entries.push(FileEntry {
                    path: path.clone(),
                    area: Area::Staged,
                    code: x,
                });
            }
            if y != ' ' {
                entries.push(FileEntry {
                    path,
                    area: Area::Modified,
                    code: y,
                });
            }
        }
        if let Some(base) = &self.amend_base {
            entries.retain(|entry| entry.area != Area::Staged);
            let output = self.git(
                &[
                    "diff",
                    "--cached",
                    "--name-status",
                    "--no-renames",
                    "-z",
                    base,
                    "--",
                ],
                None,
            )?;
            let mut tokens = output.split(|b| *b == 0).filter(|s| !s.is_empty());
            while let (Some(status), Some(path)) = (tokens.next(), tokens.next()) {
                let path = String::from_utf8(path.to_vec())
                    .map_err(|_| "A file path is not valid UTF-8")?;
                if !entries
                    .iter()
                    .any(|entry| entry.area == Area::Conflict && entry.path == path)
                {
                    entries.push(FileEntry {
                        path,
                        area: Area::Staged,
                        code: status[0] as char,
                    });
                }
            }
        }
        entries.sort_by(|a, b| {
            area_order(a.area)
                .cmp(&area_order(b.area))
                .then(a.path.cmp(&b.path))
        });
        Ok(entries)
    }
    pub fn diff(&self, entry: &FileEntry) -> Result<Diff, String> {
        if entry.area == Area::Untracked {
            let bytes = std::fs::read(self.root.join(&entry.path)).map_err(|e| e.to_string())?;
            if bytes.len() > 2_000_000 {
                return Err("File is too large to preview; use whole-file actions".into());
            }
            if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
                return Err("Binary file cannot be shown as text; use whole-file actions".into());
            }
            let output = Command::new("git")
                .current_dir(&self.root)
                .args([
                    "diff",
                    "--no-index",
                    "--no-color",
                    "--",
                    "/dev/null",
                    &entry.path,
                ])
                .output()
                .map_err(|e| e.to_string())?;
            if !matches!(output.status.code(), Some(0 | 1)) {
                return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
            }
            return Ok(parse_diff(
                String::from_utf8(output.stdout).map_err(|_| "Diff is not valid UTF-8")?,
            ));
        }
        let mut args = vec![
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
        ];
        if entry.area == Area::Staged {
            args.push("--cached");
            if let Some(base) = &self.amend_base {
                args.push(base);
            }
        }
        args.extend(["--", &entry.path]);
        let output = self.git(&args, None)?;
        let raw = String::from_utf8(output).map_err(|_| "Diff is not valid UTF-8")?;
        Ok(parse_diff(raw))
    }
    pub fn apply_lines(
        &self,
        entry: &FileEntry,
        original: &Diff,
        selected: &[usize],
        op: Operation,
    ) -> Result<(), String> {
        if !matches!(
            (entry.area, op),
            (Area::Modified, Operation::Stage | Operation::Revert)
                | (Area::Untracked, Operation::Stage)
                | (Area::Staged, Operation::Unstage)
        ) {
            return Err("This operation is not available for this section".into());
        }
        if entry.code != 'M' && entry.area != Area::Untracked {
            return Err("Line operations currently support modified tracked files; use whole-file actions for additions, renames, and deletions".into());
        }
        if self.diff(entry)?.raw != original.raw {
            return Err("The diff changed; refresh and select the lines again".into());
        }
        let mut grouped: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for index in selected {
            if let Some(row) = original.rows.get(*index) {
                if let (Some(h), Some(l)) = (row.hunk, row.line) {
                    grouped.entry(h).or_default().push(l);
                }
            }
        }
        if grouped.is_empty() {
            return Err("Select at least one added or removed line".into());
        }
        let reverse = op != Operation::Stage;
        let mut patch = String::new();
        for (h, lines) in grouped {
            patch.push_str(&partial_patch(&original.hunks[h], &lines, reverse)?);
        }
        let mut args = vec!["apply", "--whitespace=nowarn"];
        if op != Operation::Revert {
            args.push("--cached");
        }
        args.push("-");
        self.git(&args, Some(patch.as_bytes()))?;
        Ok(())
    }
}
fn area_order(a: Area) -> u8 {
    match a {
        Area::Conflict => 0,
        Area::Staged => 1,
        Area::Modified => 2,
        Area::Untracked => 3,
    }
}

pub fn parse_diff(raw: String) -> Diff {
    let mut rows = Vec::new();
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut header = Vec::new();
    let mut current: Option<usize> = None;
    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            header.clear();
            current = None;
        }
        if line.starts_with("@@ ") {
            let h = hunks.len();
            hunks.push(Hunk {
                header: header.clone(),
                lines: vec![line.to_string()],
            });
            current = Some(h);
            rows.push(DiffLine {
                text: line.into(),
                hunk: None,
                line: None,
            });
            continue;
        }
        if let Some(h) = current {
            let i = hunks[h].lines.len();
            hunks[h].lines.push(line.into());
            let change = line.starts_with('+') || line.starts_with('-');
            rows.push(DiffLine {
                text: line.into(),
                hunk: change.then_some(h),
                line: change.then_some(i),
            });
        } else {
            header.push(line.into());
            rows.push(DiffLine {
                text: line.into(),
                hunk: None,
                line: None,
            });
        }
    }
    Diff { raw, rows, hunks }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };
    fn setup() -> Repo {
        let p = std::env::temp_dir().join(format!(
            "git-soda-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        let cmd = |args: &[&str]| {
            let x = Command::new("git")
                .current_dir(&p)
                .args(args)
                .output()
                .unwrap();
            assert!(x.status.success(), "{}", String::from_utf8_lossy(&x.stderr));
        };
        cmd(&["init", "-q"]);
        cmd(&["config", "user.name", "Test"]);
        cmd(&["config", "user.email", "test@example.com"]);
        fs::write(p.join("file with spaces"), "one\nold\nlast\n").unwrap();
        cmd(&["add", "."]);
        cmd(&["commit", "-qm", "base"]);
        Repo::open(&p).unwrap()
    }
    fn entry(repo: &Repo, area: Area) -> FileEntry {
        repo.status()
            .unwrap()
            .into_iter()
            .find(|f| f.area == area)
            .unwrap()
    }
    fn find(diff: &Diff, prefix: char) -> usize {
        diff.rows
            .iter()
            .position(|r| r.line.is_some() && r.text.starts_with(prefix))
            .unwrap()
    }
    #[test]
    fn stage_and_unstage_one_line_without_touching_worktree() {
        let repo = setup();
        fs::write(repo.root.join("file with spaces"), "one\nnew\nlast\n").unwrap();
        let f = entry(&repo, Area::Modified);
        let d = repo.diff(&f).unwrap();
        repo.apply_lines(&f, &d, &[find(&d, '+')], Operation::Stage)
            .unwrap();
        assert_eq!(
            repo.git(&["show", ":file with spaces"], None).unwrap(),
            b"one\nold\nnew\nlast\n"
        );
        let f = entry(&repo, Area::Staged);
        let d = repo.diff(&f).unwrap();
        repo.apply_lines(&f, &d, &[find(&d, '+')], Operation::Unstage)
            .unwrap();
        assert_eq!(
            repo.git(&["show", ":file with spaces"], None).unwrap(),
            b"one\nold\nlast\n"
        );
        assert_eq!(
            fs::read(repo.root.join("file with spaces")).unwrap(),
            b"one\nnew\nlast\n"
        );
    }
    #[test]
    fn revert_selection_changes_only_worktree() {
        let repo = setup();
        fs::write(repo.root.join("file with spaces"), "one\nnew\nlast\n").unwrap();
        let f = entry(&repo, Area::Modified);
        let d = repo.diff(&f).unwrap();
        let selection = vec![find(&d, '-'), find(&d, '+')];
        repo.apply_lines(&f, &d, &selection, Operation::Revert)
            .unwrap();
        assert_eq!(
            fs::read(repo.root.join("file with spaces")).unwrap(),
            b"one\nold\nlast\n"
        );
    }
    #[test]
    fn refuses_stale_diff() {
        let repo = setup();
        fs::write(repo.root.join("file with spaces"), "one\nnew\nlast\n").unwrap();
        let f = entry(&repo, Area::Modified);
        let d = repo.diff(&f).unwrap();
        fs::write(repo.root.join("file with spaces"), "one\nnewer\nlast\n").unwrap();
        assert!(repo
            .apply_lines(&f, &d, &[find(&d, '+')], Operation::Stage)
            .unwrap_err()
            .contains("changed"));
        assert_eq!(repo.git(&["diff", "--cached"], None).unwrap(), b"");
    }
    #[test]
    fn separates_untracked_and_staged() {
        let repo = setup();
        fs::write(repo.root.join("new"), "hello\n").unwrap();
        fs::write(repo.root.join("file with spaces"), "changed\n").unwrap();
        let files = repo.status().unwrap();
        assert!(files
            .iter()
            .any(|f| f.path == "new" && f.area == Area::Untracked));
        assert!(files
            .iter()
            .any(|f| f.path == "file with spaces" && f.area == Area::Modified));
    }
    #[test]
    fn stage_selected_lines_of_untracked_file_and_reject_stale_preview() {
        let repo = setup();
        let path = repo.root.join("new file");
        fs::write(&path, "first\nsecond\nthird\n").unwrap();
        let file = entry(&repo, Area::Untracked);
        let diff = repo.diff(&file).unwrap();
        let second = diff
            .rows
            .iter()
            .position(|row| row.text == "+second")
            .unwrap();
        repo.apply_lines(&file, &diff, &[second], Operation::Stage)
            .unwrap();
        assert_eq!(repo.git(&["show", ":new file"], None).unwrap(), b"second\n");
        assert_eq!(fs::read(path).unwrap(), b"first\nsecond\nthird\n");
        assert!(repo
            .apply_lines(&file, &diff, &[second], Operation::Stage)
            .is_err());
    }
    #[test]
    fn stage_both_sides_of_missing_newline_change() {
        let repo = setup();
        let path = repo.root.join("file with spaces");
        fs::write(&path, "one\nold").unwrap();
        repo.git(&["add", "--", "file with spaces"], None).unwrap();
        repo.git(&["commit", "-qm", "no newline"], None).unwrap();
        fs::write(&path, "one\nnew").unwrap();
        let file = entry(&repo, Area::Modified);
        let diff = repo.diff(&file).unwrap();
        repo.apply_lines(
            &file,
            &diff,
            &[find(&diff, '-'), find(&diff, '+')],
            Operation::Stage,
        )
        .unwrap();
        assert_eq!(
            repo.git(&["show", ":file with spaces"], None).unwrap(),
            b"one\nnew"
        );
    }
    #[test]
    fn stages_selection_across_multiple_hunks() {
        let repo = setup();
        let path = repo.root.join("file with spaces");
        let before: String = (0..60).map(|i| format!("line {i}\n")).collect();
        fs::write(&path, &before).unwrap();
        repo.git(&["add", "--", "file with spaces"], None).unwrap();
        repo.git(&["commit", "-qm", "many lines"], None).unwrap();
        let after = before
            .replace("line 2\n", "changed 2\n")
            .replace("line 55\n", "changed 55\n");
        fs::write(&path, &after).unwrap();
        let f = entry(&repo, Area::Modified);
        let d = repo.diff(&f).unwrap();
        assert_eq!(d.hunks.len(), 2);
        let rows: Vec<_> = d
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.line.is_some())
            .map(|(i, _)| i)
            .collect();
        repo.apply_lines(&f, &d, &rows, Operation::Stage).unwrap();
        assert_eq!(
            repo.git(&["show", ":file with spaces"], None).unwrap(),
            after.as_bytes()
        );
    }
}
