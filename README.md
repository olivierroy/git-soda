# Git Soda

A mouse-first Git review tool for a terminal pane. It shows staged, modified, untracked and conflicted files separately, with a syntax-colored diff beside the list.

![Git Soda showing a file list and a syntax-colored diff](docs/screenshot.png)

## Install and run

Requires a recent stable Rust toolchain, Cargo and Git. From this checkout:

```sh
cargo install --path . --locked
```

Then run `git-soda` inside a Git repository, or pass a repository path: `git-soda /path/to/repository`. Make sure Cargo's bin directory is on your `PATH`. The executable and repository must be on the same machine.

To build without installing, run `cargo build --release --locked` and use `target/release/git-soda`.

## Review

- The file list shows added (`+`) and deleted (`-`) line counts for each text file and section. Staged and unstaged counts are separate; section totals follow the current file filter. Binary files are excluded from counts.
- Click a file; drag over the changed diff lines to select them. Selected lines have a blue background. Press `Ctrl+C` or `y`, or right-click and choose Copy selected lines, to copy them with their diff prefixes. Clipboard access requires terminal support for OSC 52.
- Click **Stage**, **Unstage** or **Revert** in the bottom bar, or right-click for the actions menu. Revert changes the working tree and asks for confirmation.
- Right-click a file to stage or unstage it, copy its relative path, or delete it (with confirmation). Modified files also have a whole-file revert action.
- Click the commit subject box, type a subject, and press Enter to commit. Click the body box, or press `Ctrl+B` while editing, to write an optional multiline body; press `Ctrl+B` to return to the subject. Use `Ctrl+Left` / `Ctrl+Right` to move by word; in the body, `Ctrl+Up` / `Ctrl+Down` move between lines. Only staged changes are committed. To amend the last commit, stage any changes and press `A` or click **Amend**, then edit the prefilled subject and body if needed. Review and edit the combined previous commit and current index in **STAGED**, and press `A` again, or Enter in the message box, to confirm. Press Esc to cancel amend mode. The existing commit body is prefilled. Amending rewrites the last commit.
- Press `/` or click the Files title to filter paths as you type. Press Enter or Esc to finish editing; press Esc again to clear the filter. Matching ignores case.
- The diff shows old and new line numbers and a change count. With the diff focused, use `[` and `]` to move between hunks. Press `f` or `Ctrl+F` to search the current diff, Enter to find the next match, and Esc to finish; use `n` / `N` for the next / previous match and Esc to clear the search.
- Press `?` for the complete keyboard shortcut reference; use the arrow keys or mouse wheel to scroll it and `Esc` to close it. The active pane has a cyan border. Git errors open in a scrollable window.
- Drag the ↔ divider to resize the file pane. Scroll the file and diff panes with the mouse wheel or drag their scrollbars. Click either pane or press `Tab` to switch keyboard focus between files and the diff. Arrow keys move, `Space` selects a line, and `Shift` + arrow extends a selection. `s` stages or unstages the current file, selected lines, or the hunk under the diff cursor when no lines are selected; `x` reverts the file, selection, or current hunk after confirmation. The shortcut bar changes with the active pane, file and dialog, and its actions can also be clicked. `r` refreshes and `q` quits.

Clipboard copying uses the terminal's OSC 52 support.

## Current limitations

Git Soda does not yet have complete Git Cola parity. Partial-line staging supports modified tracked text files and untracked text files. Partial unstaging and reverting support modified tracked text files; binary, renamed, added and deleted tracked files still require whole-file actions. Some partial selections involving a missing-final-newline marker require selecting both sides of the change. Diff lines are selected as rows, not individual characters.

The repository is normally checked for changes every two seconds; the view refreshes when the file list or selected diff changes. Checks pause during commits and certain interactions. A partial operation refuses to apply if the diff has changed since selection. A selection across multiple hunks is applied as one Git patch, so Git either accepts or rejects it as a whole. A failed operation displays Git's error.

Run `cargo test` to exercise patch staging, unstaging, reverting, stale-diff protection, file categories and mouse selection against temporary repositories.
