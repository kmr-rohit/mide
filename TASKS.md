# Tasks

Working list for mide. Update it as things move. `[x]` done, `[~]` in progress or waiting on someone, `[ ]` not started.
Owner: **me** = the maintainer (needs accounts, a Mac, or a decision), **claude** = can be done in a Claude Code session.

Last updated: 2026-12-03

## Now: 0.4.0 released 2026-12-03

- [x] Zoom (⌘+ ⌘- ⌘0).
- [x] Type errors after save: confirmed against rust-analyzer (ignored test `rust_analyzer_reports_a_type_error_after_save`).
- [x] Progress throttling, incremental sync, completion, hover, symbols, references, rename, problems list, custom servers.
- [x] Editor: soft wrap, folding, very long lines, minimap, split panes.
- [x] Git: stage selected lines, history search, branch rename/delete, rebase, conflict resolution. Fixed a Stage Hunk bug found by the new tests.
- [x] Terminal: search, ⌘-click links, split, send working diff.
- [x] Docs, README, roadmap, changelog; CI uses checkout@v5.
- [~] **Manual pass in the app** (owner: me). Checked on screen: soft wrap, folding, zoom, minimap, split panes, completion, accept with Tab, hover.
      **Not yet tried on screen:** go to symbol, references, rename, problems list, custom server, mouse hover, minimap dragging, clicking between panes,
      every git palette command, terminal search, ⌘-click links, terminal split, send diff, folding marker with git changes, IME input in wrapped text.
- [x] Release: 0.4.0 published. Verified with the one-line installer into temporary folders: it picks the DMG, the checksum matches, the app is 0.4.0 and universal (arm64 + x86_64), and `mide.rb` is attached.
- [x] Website: homepage redesigned as a stack of tiles, with new 0.4.0 screenshots and demo video (PR #1).
- [ ] Next (0.5.0, proposed): git in the left sidebar (changes and commit box above a compact graph, toolbar icons, diffs as tabs).
- [ ] Dock shows two mide icons when opening a new window: not reproduced; need a screenshot or `ps` output. Old copies under `target/` are also registered as apps.

Owner-only, in parallel, not blocking 0.4.0:

- [~] **Notarize the installer** (owner: me). Needs a paid Apple Developer account: Developer ID Application and Installer
      certificates, an app-specific password, then the repository secrets listed in `docs/notes/RELEASING.md`.
      Once the secrets exist, the Release workflow signs and notarizes the `.pkg` and `.dmg` by itself.

## Reach (from the editor comparison)

Distribution
- [x] One-line installer `scripts/install.sh` (no sudo with a DMG release; falls back to the package for older ones; checksum-verified; `--uninstall`). Tested against the real 0.2.0 release with `sudo` stubbed. Docs updated. Becomes the sudo-free path once a release ships a DMG.
- [x] Disk image script `scripts/dmg.sh`, built and mounted locally (unsigned). Added to the release workflow.
- [x] Homebrew cask generator `scripts/cask.sh`, output syntax-checked. Added to the release workflow.
- [ ] Create the `homebrew-mide` tap repo and publish `Casks/mide.rb` (owner: me; steps in `docs/notes/RELEASING.md`).
      Test with `brew install --cask` on a clean Mac after the first release that includes `mide.rb`.
- [x] Release workflow verified end to end with v0.3.0: the DMG and cask steps ran and their files are on the release.

Show it
- [x] Screenshots of the editor, language servers, git, terminal and palette are on the site and in the README (taken from mide on its own source; the git one has the committer email painted out).
- [x] The homepage already has a demo video (`site-src/assets/mide-demo.mp4`, a Go project, git history and Copilot in the terminal). The README does not show it yet.
- [~] A newer demo recording (owner: me). `scripts/demo.sh record` prepares the 1M-line file and plays a scripted run while `screencapture` records the screen (needs Accessibility and Screen Recording permission; it only types while mide is frontmost). It now also writes `dist/demo/demo.json` (window position and a time mark per step), which the Remotion project in `demo/` uses to cut the launch video; until there is a recording, `demo/` builds the video from the screenshots. **Not recorded yet**: rehearse with `scripts/demo.sh play`, record, then `cd demo && npm run render`. The site has a new 57 s demo; the launch videos for social posts render into `demo/out/` (not committed). Still to do: add a video to the README.
- [ ] Head-to-head benchmark page: the same 1M-line file in mide, Zed, VS Code and Sublime, with the method and script published and
      the cases mide loses included (owner: claude for the script and page, me for running it on the other editors).
- [x] README comparison table, honest about the gaps (LSP, extensions, macOS only).
- [x] Roadmap page brought up to date with what 0.2.0 shipped.

Announce
- [ ] Blog post: "Find on a 35 MB file: 269 ms to under 1 ms" (the block-scan design). Basis for Show HN, r/rust, This Week in Rust, Lobsters.
- [ ] Show HN, after notarization and the demo exist (owner: me).
- [~] Build-in-public posts on X. Reply to the Find question drafted; post it after CI and the site deploy are done.

## Product: after 0.4.0

- [ ] Language servers: snippets, signature help, code actions, formatting.
- [ ] Linux port (GPUI supports it; PTY, file watching and packaging need work).
- [ ] The same file in both split panes; soft wrap beyond 20,000 lines; wrapped-aware Home/End and page movement.
- [ ] Menus in the git window for the branch, rebase and conflict actions.
- [ ] A problems panel that stays open (today it is a searchable list).
- [ ] Debugger, extensions.
- [ ] Automatic updates.

## Housekeeping

- [x] Released 0.3.0 (unsigned) on 2026-11-24. Verified against the real release: the install one-liner picks the DMG, the checksum matches, the app is 0.3.0 and universal (arm64 + x86_64), and `mide.rb` is attached. A signed and notarized release follows once the Apple secrets exist.
- [ ] Publish the Homebrew cask: create the `homebrew-mide` repo and copy `mide.rb` from the release to `Casks/mide.rb`.
- [ ] Post the release announcement (X and LinkedIn).
- [ ] Run the Find bar changes through a manual pass on a real file with the bar open and a big file open
      (done once for the happy path; edit-while-searching on a 1M-line file not yet tried).
- [ ] Add the new "match at the end" benchmarks to `docs/notes/PERFORMANCE.md` if it lists benchmarks by name.
- [x] The release page for v0.3.0 has the `.dmg` and `mide.rb`.
