# Changelog

## 0.4.0 (2026-12-03)

* **Language support you can work with.** Code completion, hover documentation, go to symbol (⌘R), find references (⇧F12), rename (F2) and a list of all problems (⇧⌘M). Documents are synced incrementally, progress reports no longer flood the status bar, and `[language_server.NAME]` in `config.toml` picks a different server.
* **Views.** Zoom (⌘+ ⌘- ⌘0), soft wrap (⌥Z), code folding (⌥⌘[ ⌥⌘]), a minimap and split panes (⌥⌘\).
* **Very long lines** are laid out only where visible: typing in a 3.4 MB single-line file went from about 47 ms to a median 2.6 ms of frame work.
* **Git** (command palette): stage selected lines, search history, rename / delete / force delete branches, rebase with continue, skip and abort, list conflicted files and accept current, incoming or both.
* **Terminal:** search the scrollback (⌘F), ⌘-click URLs and `file:line` references, split into two sessions (⌘\), and send the working diff to a session.

Fixed:

* **Stage Hunk** could place newly added lines at the wrong position when an earlier hunk in the file was not staged.
* After choosing a command from the palette, the keyboard stayed unfocused until you clicked.

## 0.3.0 (2026-11-24)

* **Find is about 200x faster on big files.** On a 1,000,000-line (35 MB) file, Find next to a match at the very end went from 269 ms to under 1 ms, and typing in the Find bar from 537 ms to 1.6 ms per keystroke. Search now scans large blocks in one pass across all cores. Files over 4 million characters are searched off the UI thread, so typing never waits on it. Select All Occurrences is 7x faster.
* **Language servers.** mide now starts the language server installed for the file you open (rust-analyzer, typescript-language-server, pyright, gopls, clangd, zls, sourcekit-lsp, bash-language-server) and shows its errors and warnings as wavy underlines, with counts and the message under the caret in the status bar. **F12** goes to a definition, **F8** / **⇧F8** step through the problems. If no server is installed, mide shows the install command. Turn it off with `language_servers = false` under `[workspace]`. Completion and hover are not built yet.
* **Work/personal profiles.** Define `[profile.work]`, `[profile.personal]` in `config.toml` and switch from the status bar (or Profile: Switch…). A profile sets the git identity and SSH key, `KUBECONFIG` and any environment variables, for every git action in the window and every terminal. Nothing global (`git config --global`) is changed, so other windows and apps are unaffected. Folder rules select a profile automatically; the choice is remembered per folder.
* Running terminals follow the switch: idle shells are switched in place, busy ones (Claude, vim, builds) are flagged ⚠ until you run Profile: Restart Stale Terminals. zsh sessions apply the profile after your `.zshrc`, so an `export` in your rc file cannot undo it.
* The git window shows who you are committing as.
* **⌘-click goes to the definition** in files with a language server (in other files it still adds a cursor); **⌥-click** always adds a cursor. The problem count in the status bar is its own button that jumps to the next problem, instead of opening the git window.
* The Find bar's fields support select all, copy, cut and shift-arrow selection, and a chevron shows or hides the Replace row.
* New one-line installer (`scripts/install.sh`).
* Each release now also ships a drag-to-Applications disk image and a Homebrew cask file (`scripts/dmg.sh`, `scripts/cask.sh`).
* The README compares mide with Zed, Sublime Text and VS Code, including what it does not have yet; the roadmap page is brought up to date.
* The README and website now have screenshots of the editor, language servers, git and the terminal.

## 0.2.0 (2026-11-23)

Data safety (the P0 items from the product review):

* Files changed on disk (by git, a formatter, an AI agent) are noticed. Clean tabs reload by themselves; a tab with unsaved edits shows a bar to **Reload** or **Keep mine**, and saving is blocked until you choose.
* Session restore: reopening a folder brings back its tabs, caret positions and scroll offsets (`[workspace] restore_session`).
* Crash recovery: unsaved text is backed up every few seconds and offered back after a crash.
* New File (⌘N), Save As (⇧⌘S), and a sidebar right-click menu: new file/folder, rename, reveal in Finder, copy path, move to Trash.
* Binary files are refused before they are read into memory.

Everyday editing:

* Find in Files (⇧⌘F): streaming background search honoring `.gitignore`, with case, whole-word and regex toggles.
* The file's indentation (tabs, 2 or 4 spaces) is detected and used for Tab, indent and Enter; the status bar shows it.
* Auto-indent after `{`, `[`, `(` (and `:` in Python and YAML), `{|}` opens into three lines.
* Brackets and quotes close themselves, wrap a selection, step over the closer, and Backspace removes an empty pair.
* Scrollbars in the editor (draggable) and the sidebar; the sidebar list is virtualized, so huge folders stay smooth.
* Clicking the Dock icon after closing the window opens a window again.

Windows, menus and git in the editor:

* New Window (⇧⌘N) and Open Folder in New Window (⌥⌘O); the sidebar menu on a folder has "Open in New Window". Quit counts unsaved files in every window.
* Right-click menus: in the editor (cut/copy/paste, find, line commands, comment, send to terminal, stage/revert hunk), on tabs (close, close others, close to the right, copy path, reveal) and in the sidebar.
* Send Selection to Terminal (with `file:lines` and a fenced block) and Send File Path (as `@file` for Claude and Copilot sessions), pasted so nothing runs until you press Enter.
* Tab bar scrolls sideways when full, keeps the active tab in view, truncates long names, and tabs can be dragged to reorder.
* Keybindings file `~/.config/mide/keymap.toml` (Preferences: Edit Keybindings / Reload Keymap; saving it reloads). Chords and unbinding are supported.
* Git diff view wraps long lines onto extra rows (toolbar toggle "Wrap: on/off"), following the window and column widths.
* Git gutter markers (green added, blue modified, red deleted lines versus the staged file), Stage Hunk, Revert Hunk, Next/Previous Change (⌥⌘↓/↑), and the blame of the caret line in the status bar.

Fixed:

* Right-click menu entries did nothing: the press that clicked an entry also dismissed the menu first.
* Closing the last window left a Dock icon that could not bring the app back; the Dock icon, `mide <path>` and Finder now open a window again.

## 0.1.0

First public release.

* Editor: rope buffer, multi-cursor, regex find and replace, line commands, grouped undo, Sublime-style syntax highlighting.
* Git window: commit graph, side-by-side diffs, stage, commit, amend, push, pull, fetch, branch, stash, cherry-pick, revert.
* Terminal panel: sessions, profiles (Shell, Claude Code, GitHub Copilot), docking, mouse support, scrollback.
* Light and dark themes, command palette, go to file, workspace trust for project commands.
* macOS installer package and `mide` command-line launcher.
