//! The window's root view: sidebar, tab bar, active editor, status bar.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    WeakEntity, actions, div, prelude::*, px, rgb, svg, App, ClickEvent, Context, Entity, EntityId, FocusHandle,
    Focusable, FontWeight, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    uniform_list, ClipboardItem, Pixels, ScrollStrategy, UniformListScrollHandle, Point, PathPromptOptions, Render, SharedString, Window, CursorStyle, rgba,
};
use mide_core::Buffer;
use mide_fuzzy::Kind;
use mide_files::{Changes, FileTree, Watcher};
use mide_git::{Repo, StatusSummary};
use mide_syntax::{Syntaxes, Theme};

use crate::assets::file_icon;
use crate::config::{self, Config, Tools};
use crate::editor::{DiskCheck, EditorEvent, EditorView};
use crate::session::{SessionState, Store, TabState};
use crate::fonts::{self, Fonts};
use crate::lsp;
use crate::git_view::{GitEvent, GitView};
use crate::layout::{self, Dock, Layout};
use crate::perf;
use crate::theme::{self, ui};
use crate::trust;
use crate::palette::{Choice, Command, Item, Palette, PaletteEvent};
use crate::terminal_view::{TerminalEvent, TerminalView};
use crate::profile::{self, ProfileDef};
use crate::recent;
use crate::search_view::{SearchEvent, SearchView};

actions!(
    workspace,
    [Save, SaveAs, NewFile, FindInFiles, NewWindow, OpenFolderInNewWindow, SendSelectionToTerminal, SendPathToTerminal, StageHunk, RevertHunk, NextChange, PrevChange, GoToDefinition, GoToSymbol, FindReferences, RenameSymbol, ShowProblems, NextProblem, PrevProblem, CloseTab, NextTab, PrevTab, Quit, ToggleGit, OpenFolder, QuickOpen, CommandPalette, ToggleTerminal, NewTerminal, ToggleSidebar, CloseFolder, ToggleTheme, GotoLine, ZoomIn, ZoomOut, ZoomReset, SplitTerminal, ToggleWrap, ToggleMinimap, SplitEditor]
);

/// Payload for dragging the terminal panel by its header to another dock.
#[derive(Clone)]
struct DraggedPanel;

/// The little label that follows the cursor while dragging a panel.
struct DragGhost(SharedString);

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(12.))
            .py(px(6.))
            .rounded(px(5.))
            .bg(rgb(ui().accent))
            .text_color(rgb(ui().on_accent))
            .text_size(px(12.))
            .shadow_lg()
            .child(self.0.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResizeTarget {
    Sidebar,
    TerminalBottom,
    TerminalLeft,
    TerminalRight,
}

struct ResizeDrag {
    target: ResizeTarget,
    /// Mouse coordinate (x, or y for the bottom dock) when the drag began.
    start: f32,
    /// The panel's size when the drag began.
    size: f32,
}
const MAX_QUICK_OPEN_FILES: usize = 50_000;

struct Session {
    name: String,
    /// The terminal profile it was started from (Shell, Claude, ...), to restart it.
    spawned_from: String,
    /// A plain shell (not a command like `claude`): it can be switched in place when idle.
    plain: bool,
    /// Still running with the environment of an earlier work/personal profile.
    stale: bool,
    view: Entity<TerminalView>,
}

/// What the name prompt (opened from the sidebar menu) will do with the text typed.
#[derive(Debug, Clone)]
enum NameAction {
    NewFile(PathBuf),
    NewFolder(PathBuf),
    Rename(PathBuf),
    RenameBranch(String),
}

/// What choosing a branch from the list does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchPick {
    Delete,
    ForceDelete,
    Rebase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CtxAction {
    NewFile,
    NewFolder,
    Rename,
    Trash,
}

/// What a menu entry does when chosen.
enum MenuAct {
    Sidebar(CtxAction),
    /// Run an editor/workspace action on the focused editor.
    Dispatch(Box<dyn gpui::Action>),
    SendSelection,
    SendPath(PathBuf),
    CloseTab(usize),
    CloseOthers(usize),
    CloseRight(usize),
    CopyText(String, &'static str),
    Reveal(PathBuf),
    OpenInNewWindow(PathBuf),
    StageHunk,
    RevertHunk,
}

struct Entry {
    label: String,
    hint: &'static str,
    /// `None` is a separator line.
    act: Option<MenuAct>,
}

fn item(label: &str, hint: &'static str, act: MenuAct) -> Entry {
    Entry { label: label.to_owned(), hint, act: Some(act) }
}

fn separator() -> Entry {
    Entry { label: String::new(), hint: "", act: None }
}

/// A right-click menu (sidebar row, editor or tab).
struct CtxMenu {
    pos: Point<Pixels>,
    /// File or folder the menu was opened on (sidebar actions).
    path: PathBuf,
    is_dir: bool,
    entries: Vec<Entry>,
}

/// Payload for dragging a tab to a new position.
#[derive(Clone)]
struct DraggedTab {
    ix: usize,
    title: SharedString,
}

enum PaletteKind {
    EnvProfiles,
    Name { placeholder: String, initial: String },
    GotoLine,
    ConfirmSwitch { dirty: usize, name: String },
    Files,
    Commands,
    Profiles,
    /// A ready-made list of places (symbols, references, problems).
    Places { items: Vec<Item>, placeholder: &'static str },
}


const ROW_HEIGHT: f32 = 22.0;

pub struct Workspace {
    /// Language servers for the open files (diagnostics, go to definition).
    lsp: lsp::Hub,
    /// Per editor: the latest scheduled text sync, so only the last pause in typing sends.
    lsp_sync_gen: HashMap<EntityId, u64>,
    /// A rename waiting for the new name.
    pending_rename: Option<(Entity<EditorView>, mide_lsp::types::Position)>,
    branch_pick: Option<BranchPick>,
    /// Two sessions shown side by side whenever either is the active one.
    term_split: Option<(EntityId, EntityId)>,
    /// With a split editor: the tab in the pane that is not active, and whether that pane is on the left.
    other_pane: Option<(EntityId, bool)>,
    root: Option<PathBuf>,
    tree: Option<FileTree>,
    recent: Vec<PathBuf>,
    layout: Layout,
    resizing: Option<ResizeDrag>,
    config: Config,
    /// What the background probe of your login shell found (see `probe_login_shell`).
    probed_tools: Tools,
    terminals: Vec<Session>,
    active_term: usize,
    show_term: bool,
    pending_term_close: Option<EntityId>,
    /// Folder waiting for the "discard unsaved changes?" answer.
    pending_open: Option<PathBuf>,
    palette: Option<Entity<Palette>>,
    search: Option<Entity<SearchView>>,
    palette_prev_focus: Option<FocusHandle>,
    tabs: Vec<Entity<EditorView>>,
    active: usize,
    syntaxes: Arc<Syntaxes>,
    theme: Arc<Theme>,
    focus_handle: FocusHandle,
    git: Option<StatusSummary>,
    git_view: Option<Entity<GitView>>,
    show_git: bool,
    message: Option<SharedString>,
    message_gen: u64,
    pending_discard: Option<EntityId>,
    pending_quit: bool,
    rows_cache: RefCell<(u64, Rc<Vec<mide_files::Row>>)>,
    sidebar_scroll: UniformListScrollHandle,
    tabs_scroll: gpui::ScrollHandle,
    /// Active work/personal profile (name) and where it came from.
    active_profile: Option<String>,
    profile_state: profile::State,
    profile_file: PathBuf,
    zsh_wrapper: Option<PathBuf>,
    store: Option<Store>,
    ctx_menu: Option<CtxMenu>,
    pending_name: Option<NameAction>,
    /// Buffer revision last written to the crash-recovery backup, per tab.
    backup_revs: HashMap<EntityId, u64>,
    last_session: Option<SessionState>,
    last_title: String,
    fs_rx: Option<Receiver<Changes>>,
    _watcher: Option<Watcher>,
}

impl Workspace {
    pub fn new(root: Option<PathBuf>, initial: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        perf::mark("workspace: new() begins");
        let (lsp_hub, lsp_rx) = lsp::Hub::new();
        let mut ws = Self {
            lsp: lsp_hub,
            lsp_sync_gen: HashMap::new(),
            pending_rename: None,
            branch_pick: None,
            term_split: None,
            other_pane: None,
            root: None,
            tree: None,
            recent: recent::load(),
            layout: Layout::load(),
            resizing: None,
            config: Config::defaults(Tools::default()),
            probed_tools: Tools::default(),
            terminals: Vec::new(),
            active_term: 0,
            show_term: false,
            pending_term_close: None,
            pending_open: None,
            palette: None,
            search: None,
            palette_prev_focus: None,
            tabs: Vec::new(),
            active: 0,
            syntaxes: Syntaxes::load_default(),
            theme: Arc::new(Theme::default_dark()),
            focus_handle: cx.focus_handle(),
            git: None,
            git_view: None,
            show_git: false,
            message: None,
            message_gen: 0,
            pending_discard: None,
            pending_quit: false,
            rows_cache: RefCell::new((0, Rc::new(Vec::new()))),
            sidebar_scroll: UniformListScrollHandle::new(),
            tabs_scroll: gpui::ScrollHandle::new(),
            active_profile: None,
            profile_state: profile::state_path().map(|p| profile::State::load_from(&p)).unwrap_or_default(),
            profile_file: profile_file_path(),
            zsh_wrapper: config_dir().and_then(|d| profile::install_zsh_wrapper(&d)),
            store: Store::default_store(),
            ctx_menu: None,
            pending_name: None,
            backup_revs: HashMap::new(),
            last_session: None,
            last_title: String::new(),
            fs_rx: None,
            _watcher: None,
        };
        perf::mark("workspace: struct built (syntaxes, layout, recents)");
        // Messages from language server threads arrive here and are applied on the UI thread.
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Ok(msg) = lsp_rx.recv().await {
                if this.update(cx, |ws, cx| ws.on_lsp(msg, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        theme::set(ws.layout.theme);
        window.focus(&ws.focus_handle);
        if let Some(e) = crate::keymap::take_errors().into_iter().next() {
            ws.flash(e, cx);
        }
        ws.load_config(cx);
        perf::mark("workspace: config + fonts loaded");
        if let Some(root) = root {
            ws.open_folder(root, window, cx);
        }
        if let Some(path) = initial {
            ws.open_file(&path, window, cx);
        }
        if std::env::var_os("MIDE_OPEN_GIT").is_some() {
            ws.set_git_visible(true, window, cx);
        }

        if let Some(n) = std::env::var("MIDE_PERF_TYPING").ok().and_then(|v| v.parse::<usize>().ok()) {
            ws.spawn_perf_script(n, cx);
        }

        // Learn which AI CLIs your login shell can run (Finder-launched apps lack your PATH).
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let tools = cx.background_executor().spawn(async { config::probe_login_shell() }).await;
            let _ = this.update(cx, |ws, cx| {
                if ws.probed_tools != tools {
                    ws.probed_tools = tools;
                    ws.load_config(cx);
                    cx.notify();
                }
            });
        })
        .detach();

        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            if this.update(cx, |ws, cx| ws.poll_fs(cx)).is_err() {
                break;
            }
        })
        .detach();
        // Every few seconds: keep unsaved text safe and remember what is open.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            if this
                .update(cx, |ws, cx| {
                    ws.backup_tick(cx);
                    ws.persist_session(cx);
                })
                .is_err()
            {
                break;
            }
        })
        .detach();
        ws
    }

    /// Open `path` as the project folder.
    ///
    /// With a project already open, this replaces the whole workspace: its files and
    /// terminal sessions are closed (set `[workspace] keep_open_on_switch = true` to
    /// keep them instead). If any file has unsaved changes you are asked first.
    pub fn open_folder(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() || self.config.keep_open_on_switch {
            return self.switch_folder(path, false, window, cx);
        }
        let dirty = self.tabs.iter().filter(|t| t.read(cx).buffer.is_dirty()).count();
        if dirty == 0 {
            return self.switch_folder(path, true, window, cx);
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.pending_open = Some(path);
        self.close_palette(false);
        self.open_palette(PaletteKind::ConfirmSwitch { dirty, name }, window, cx);
    }

    /// Make `path` the project: the sidebar, git state, watcher and config follow it.
    /// `close_all` also closes the previous workspace's files and terminals.
    fn switch_folder(&mut self, path: PathBuf, close_all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tree = match FileTree::open(&path) {
            Ok(t) => t,
            Err(e) => {
                self.flash(format!("Cannot open {}: {e}", path.display()), cx);
                return;
            }
        };
        let root = tree.root().to_owned();
        perf::mark("open_folder: tree read");
        let (watcher, fs_rx) = match Watcher::new(&root) {
            Ok((w, rx)) => (Some(w), Some(rx)),
            Err(e) => {
                eprintln!("file watching disabled: {e}");
                (None, None)
            }
        };
        perf::mark("open_folder: watcher started");
        self.close_palette(false);
        self.pending_quit = false;
        self.persist_session(cx);
        if close_all {
            self.lsp.reset();
            self.lsp_sync_gen.clear();
            // Anything unsaved was just confirmed as discarded.
            self.discard_backups(cx);
            // Dropping a terminal view ends its session without blocking.
            self.tabs.clear();
            self.active = 0;
            self.pending_discard = None;
            self.terminals.clear();
            self.active_term = 0;
            self.show_term = false;
            self.pending_term_close = None;
        }
        self.git = None;
        self.git_view = None;
        self.show_git = false;
        self.last_session = None;
        self.tree = Some(tree);
        self.root = Some(root.clone());
        self.fs_rx = fs_rx;
        self._watcher = watcher;
        recent::push(&mut self.recent, &root, recent::MAX_RECENT);
        recent::save(&self.recent);

        self.load_config(cx);
        self.choose_profile_for_folder(cx);
        // Start this project's configured sessions only if nothing is running yet,
        // so switching folders never piles up duplicate sessions.
        if self.terminals.is_empty() {
            for name in self.config.open_terminals.clone() {
                self.spawn_terminal(&name, window, cx);
            }
        }
        perf::mark("open_folder: config loaded");
        // Git status and history load in the background; ⌃⇧G is ready when they finish.
        if Repo::discover(&root).is_ok() {
            self.ensure_git_view(window, cx);
        }
        perf::mark("open_folder: git view ready");
        self.refresh_git(cx);
        self.restore_session(window, cx);
        if let Some(path) = self.active_editor().and_then(|e| e.read(cx).path.clone()) {
            if let Some(t) = self.tree.as_mut() {
                let _ = t.reveal(&path);
            }
        }

        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let kept = match (self.tabs.len(), self.terminals.len()) {
            _ if close_all => String::new(),
            (0, 0) => String::new(),
            (f, t) => format!(" — kept {f} open file{} and {t} terminal session{}", plural(f), plural(t)),
        };
        self.flash(format!("Opened {name}{kept}"), cx);
        perf::mark(&format!("folder opened ({name})"));
        if !(self.show_term && !self.terminals.is_empty() && self.terminal_has_focus(window, cx)) {
            self.focus_main(window, cx);
        }
        cx.notify();
    }

    /// Close the project folder but keep open files and terminal sessions.
    fn close_folder(&mut self, _: &CloseFolder, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            return;
        }
        self.persist_session(cx);
        self.root = None;
        self.tree = None;
        self.fs_rx = None;
        self._watcher = None;
        self.git = None;
        self.git_view = None;
        self.show_git = false;
        self.close_palette(false);
        self.config = Config::defaults(Tools::default());
        self.flash("Folder closed — open files and terminal sessions are still open", cx);
        self.focus_main(window, cx);
        cx.notify();
    }

    fn open_folder_in_new_window(&mut self, _: &OpenFolderInNewWindow, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open in New Window".into()),
        });
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let _ = cx.update(|_, cx| {
                        crate::open_main_window(cx, Some(p), None);
                    });
                }
            }
        })
        .detach();
    }

    fn prompt_open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |ws, window, cx| ws.open_folder(p, window, cx));
                }
            }
        })
        .detach();
    }

    /// Re-read branch / clean-or-dirty state on a background thread (a huge repo
    /// can take seconds, and the UI must never wait for that).
    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.git = None;
            return;
        };
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let for_root = root.clone();
            let summary = cx
                .background_executor()
                .spawn(async move { Repo::discover(&for_root).ok().and_then(|r| r.status_summary().ok()) })
                .await;
            let _ = this.update(cx, |ws, cx| {
                // Ignore the answer if the project changed while we were asking.
                if ws.root.as_ref() == Some(&root) {
                    ws.git = summary;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn poll_fs(&mut self, cx: &mut Context<Self>) {
        let Some(rx) = &self.fs_rx else { return };
        let mut any = false;
        let mut git = false;
        let mut files = false;
        while let Ok(c) = rx.try_recv() {
            if let Some(t) = self.tree.as_mut() {
                t.apply(&c);
            }
            git |= c.git || !c.paths.is_empty();
            files |= !c.paths.is_empty();
            any = true;
        }
        if files {
            self.check_open_files(cx);
        }
        if git {
            if let Some(ed) = self.active_editor().cloned() {
                ed.update(cx, |ed, cx| ed.refresh_git_info(cx));
            }
            self.refresh_git(cx);
            if let Some(v) = &self.git_view {
                v.update(cx, |v, cx| v.reload(cx));
            }
        }
        if any {
            cx.notify();
        }
    }

    // ---- work / personal profiles ---------------------------------------------------------------

    fn home_dir() -> PathBuf {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
    }

    fn active_def(&self) -> Option<&ProfileDef> {
        let name = self.active_profile.as_deref()?;
        self.config.env_profiles.iter().find(|p| p.name == name)
    }

    /// The environment git commands run in for the active profile.
    fn git_env(&self) -> mide_git::ops::GitEnv {
        let home = Self::home_dir();
        let set = self.active_def().map(|d| d.env(&home)).unwrap_or_default();
        let unset = profile::managed_keys(&self.config.env_profiles, &home)
            .into_iter()
            .filter(|k| !set.iter().any(|(s, _)| s == k))
            .collect();
        mide_git::ops::GitEnv { set, unset }
    }

    /// Write the file shells read, tell git, and tell the git window who commits now.
    fn publish_profile(&mut self, cx: &mut Context<Self>) {
        let home = Self::home_dir();
        let script = profile::env_script(self.active_def(), &self.config.env_profiles, &home);
        if let Some(dir) = self.profile_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.profile_file, script);
        if let Some(root) = &self.root {
            mide_git::ops::set_env(root, self.git_env());
        }
        let identity = self.active_def().and_then(|d| d.identity());
        if let Some(v) = &self.git_view {
            v.update(cx, |v, cx| v.set_identity(identity, cx));
        }
    }

    /// Environment and shell setup a new terminal session needs for the active profile.
    fn profile_spawn_env(&self) -> Vec<(String, String)> {
        let Some(def) = self.active_def() else { return Vec::new() };
        let mut env = def.env(&Self::home_dir());
        let shell = std::env::var("SHELL").unwrap_or_default();
        if let (true, Some(wrapper)) = (shell.ends_with("/zsh"), &self.zsh_wrapper) {
            // zsh reads its startup files from the wrapper, which applies the profile after your own.
            env.push(("MIDE_USER_ZDOTDIR".into(), std::env::var("ZDOTDIR").unwrap_or_default()));
            env.push(("ZDOTDIR".into(), wrapper.to_string_lossy().into_owned()));
            env.push(("MIDE_PROFILE_FILE".into(), self.profile_file.to_string_lossy().into_owned()));
        }
        env
    }

    /// Is this session a shell sitting at its prompt (nothing running under it)?
    fn shell_is_idle(session: &Session, cx: &App) -> bool {
        if !session.plain || session.view.read(cx).exited.is_some() {
            return false;
        }
        let pid = session.view.read(cx).pid();
        std::process::Command::new("pgrep")
            .args(["-P", &pid.to_string()])
            .output()
            .map(|o| o.status.code() == Some(1) && o.stdout.is_empty())
            .unwrap_or(false)
    }

    /// Switch the window to profile `name` (or none). `quiet` skips the summary message.
    fn apply_profile(&mut self, name: Option<String>, remember: bool, quiet: bool, cx: &mut Context<Self>) {
        let name = name.filter(|n| self.config.env_profiles.iter().any(|p| &p.name == n));
        let changed = self.active_profile != name;
        self.active_profile = name.clone();
        self.publish_profile(cx);
        if remember {
            if let Some(root) = self.root.clone() {
                self.profile_state.remember(&root, name.as_deref());
            }
            if let Some(p) = profile::state_path() {
                self.profile_state.save_to(&p);
            }
        }
        if !changed {
            cx.notify();
            return;
        }
        // Running sessions: idle shells switch in place, anything busy is flagged.
        let file = config::shell_quote(&self.profile_file.to_string_lossy());
        let (mut switched, mut stale) = (0, 0);
        for i in 0..self.terminals.len() {
            if Self::shell_is_idle(&self.terminals[i], cx) {
                let view = self.terminals[i].view.clone();
                view.update(cx, |v, _| v.run_line(&format!("source {file}")));
                self.terminals[i].stale = false;
                switched += 1;
            } else if self.terminals[i].view.read(cx).exited.is_none() {
                self.terminals[i].stale = true;
                stale += 1;
            }
        }
        if !quiet {
            let label = name.as_deref().unwrap_or("no profile");
            let who = self.active_def().and_then(|d| d.identity()).map(|i| format!(", committing as {i}")).unwrap_or_default();
            let mut msg = format!("Profile: {label}{who}");
            if switched > 0 {
                msg.push_str(&format!("; {switched} shell{} switched", plural(switched)));
            }
            if stale > 0 {
                msg.push_str(&format!("; {stale} running session{} still use the old one (Profile: Restart Stale Terminals)", plural(stale)));
            }
            self.flash(msg, cx);
        }
        cx.notify();
    }

    /// Pick the profile for the folder that was just opened (project, folder rules, last used).
    fn choose_profile_for_folder(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let chosen = profile::choose(
            &self.config.env_profiles,
            &root,
            &Self::home_dir(),
            self.config.project_profile.as_deref(),
            self.config.default_profile.as_deref(),
            &self.profile_state,
        );
        // Nothing decided: keep what this window already uses.
        let target = chosen.or_else(|| self.active_profile.clone());
        self.apply_profile(target, false, true, cx);
        self.publish_profile(cx);
    }

    fn open_profile_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.config.env_profiles.is_empty() {
            self.flash("No profiles yet: run “Profile: Edit Profiles” to add [profile.work] and [profile.personal]", cx);
            return;
        }
        self.close_palette(false);
        self.open_palette(PaletteKind::EnvProfiles, window, cx);
    }

    /// Restart sessions that still run with an old profile, keeping their terminal profile.
    fn restart_stale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stale: Vec<(usize, String)> = self
            .terminals
            .iter()
            .enumerate()
            .filter(|(_, s)| s.stale)
            .map(|(i, s)| (i, s.spawned_from.clone()))
            .collect();
        if stale.is_empty() {
            return self.flash("No terminal needs a restart", cx);
        }
        for (i, _) in stale.iter().rev() {
            self.close_session(*i, true, window, cx);
        }
        for (_, from) in &stale {
            self.spawn_terminal(from, window, cx);
        }
        self.flash(format!("Restarted {} session{}", stale.len(), plural(stale.len())), cx);
    }

    // ---- files changed on disk, session restore, crash recovery -------------------------------

    /// An open file may have been changed by git, a formatter or an AI agent.
    /// Clean buffers reload silently; buffers with unsaved edits show a bar and ask.
    fn check_open_files(&mut self, cx: &mut Context<Self>) {
        let mut notes = Vec::new();
        for t in self.tabs.clone() {
            let (check, name) = t.update(cx, |ed, cx| (ed.check_disk(cx), ed.title()));
            match check {
                DiskCheck::Reloaded => notes.push(format!("{name} reloaded: it changed on disk")),
                DiskCheck::Deleted => notes.push(format!("{name} was deleted on disk")),
                DiskCheck::Conflict => notes.push(format!("{name} changed on disk: choose Reload or Keep Mine")),
                DiskCheck::Unchanged => {}
            }
        }
        if let Some(n) = notes.into_iter().next() {
            self.flash(n, cx);
        }
    }

    fn resolve_conflict(&mut self, reload: bool, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        if reload {
            if let Err(e) = editor.update(cx, |ed, cx| ed.reload_from_disk(cx)) {
                self.flash(e, cx);
            }
        } else {
            editor.update(cx, |ed, cx| ed.keep_mine(cx));
            self.flash("Keeping your version: saving will overwrite the file on disk", cx);
        }
    }

    fn render_conflict_bar(&self, cx: &mut Context<Self>) -> gpui::Div {
        let button = |id: &'static str, label: &'static str, reload: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .px(px(8.))
                .h(px(20.))
                .flex()
                .items_center()
                .rounded(px(3.))
                .cursor_pointer()
                .bg(rgba(0xffffff22))
                .hover(|h| h.bg(rgba(0xffffff44)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.resolve_conflict(reload, cx)))
                .child(label)
        };
        div()
            .h(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .bg(rgb(0x6b5a2a))
            .text_color(rgb(0xf4ecd4))
            .text_size(px(12.))
            .child("This file changed on disk, and you have unsaved edits.")
            .child(button("conflict-reload", "Reload from disk", true, cx))
            .child(button("conflict-keep", "Keep mine", false, cx))
    }

    /// The status bar chip showing (and switching) the active profile.
    fn render_profile_chip(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        if self.config.env_profiles.is_empty() {
            return None;
        }
        let def = self.active_def();
        let color = def.and_then(|d| d.color_rgb()).unwrap_or(ui().status_text);
        let label = def.map(|d| d.name.clone()).unwrap_or_else(|| "no profile".to_owned());
        let stale = self.terminals.iter().filter(|s| s.stale).count();
        Some(
            div()
                .id("profile-chip")
                .flex()
                .items_center()
                .gap(px(5.))
                .cursor_pointer()
                .hover(|h| h.text_color(rgb(ui().status_hover_text)))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_profile_picker(window, cx)))
                .child(div().w(px(8.)).h(px(8.)).rounded(px(4.)).bg(rgb(color)))
                .child(label)
                .when(stale > 0, |d| d.child(div().child(format!("⚠ {stale}")))),
        )
    }

    fn session_state(&self, cx: &App) -> SessionState {
        let tabs: Vec<TabState> = self
            .tabs
            .iter()
            .filter_map(|t| {
                let ed = t.read(cx);
                let path = ed.path.clone()?;
                let (line, col, scroll_y) = ed.view_state();
                Some(TabState { path, line, col, scroll_y: (scroll_y * 10.0).round() / 10.0 })
            })
            .collect();
        let active_path = self.active_editor().and_then(|e| e.read(cx).path.clone());
        let active = active_path.and_then(|p| tabs.iter().position(|t| t.path == p)).unwrap_or(0);
        SessionState { tabs, active }
    }

    /// Write the list of open files and caret positions if it changed.
    fn persist_session(&mut self, cx: &mut Context<Self>) {
        if !self.config.restore_session {
            return;
        }
        let (Some(store), Some(root)) = (&self.store, &self.root) else { return };
        let state = self.session_state(cx);
        if self.last_session.as_ref() == Some(&state) {
            return;
        }
        store.save_session(root, &state);
        self.last_session = Some(state);
    }

    /// Copy unsaved text to the backup folder (and remove backups of saved files).
    fn backup_tick(&mut self, cx: &mut Context<Self>) {
        const MAX_BACKUP_CHARS: usize = 4_000_000;
        let (Some(store), Some(root)) = (&self.store, &self.root) else { return };
        for t in &self.tabs {
            let ed = t.read(cx);
            let Some(path) = &ed.path else { continue };
            let id = t.entity_id();
            if ed.buffer.is_dirty() {
                let rev = ed.buffer.revision();
                if self.backup_revs.get(&id) == Some(&rev) || ed.buffer.len_chars() > MAX_BACKUP_CHARS {
                    continue;
                }
                store.write_backup(root, path, &ed.buffer.text());
                self.backup_revs.insert(id, rev);
            } else if self.backup_revs.remove(&id).is_some() {
                store.clear_backup(root, path);
            }
        }
    }

    /// The user chose to throw unsaved work away: forget its backups too.
    fn discard_backups(&mut self, cx: &mut Context<Self>) {
        if let (Some(store), Some(root)) = (&self.store, &self.root) {
            for t in &self.tabs {
                if let Some(path) = &t.read(cx).path {
                    store.clear_backup(root, path);
                }
            }
        }
        self.backup_revs.clear();
    }

    /// Reopen last time's files at their caret positions and offer back unsaved text.
    fn restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let skip = std::env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("MIDE_PERF"));
        if skip || !self.config.restore_session || !self.tabs.is_empty() {
            return;
        }
        let (Some(root), Some(store)) = (self.root.clone(), self.store.as_ref()) else { return };
        let state = store.load_session(&root);
        let backups = store.backups(&root);
        let active_path = state.tabs.get(state.active).map(|t| t.path.clone());
        for tab in &state.tabs {
            self.open_file(&tab.path, window, cx);
            if let Some(ed) = self.tabs.last() {
                ed.update(cx, |ed, _| ed.restore_view(tab.line, tab.col, tab.scroll_y));
            }
        }
        let mut recovered = 0;
        for (file, text) in backups {
            let Some(store) = self.store.as_ref() else { break };
            // A backup identical to the file on disk is stale: drop it.
            if !file.is_file() || Buffer::open(&file).is_ok_and(|b| b.text() == text) {
                store.clear_backup(&root, &file);
                continue;
            }
            self.open_file(&file, window, cx);
            let canon = file.canonicalize().unwrap_or(file);
            if let Some(ed) = self.tabs.iter().find(|t| t.read(cx).path.as_deref() == Some(canon.as_path())).cloned() {
                ed.update(cx, |ed, cx| ed.restore_unsaved(&text, cx));
                let rev = ed.read(cx).buffer.revision();
                self.backup_revs.insert(ed.entity_id(), rev);
                recovered += 1;
            }
        }
        if let Some(i) = active_path.and_then(|p| self.tabs.iter().position(|t| t.read(cx).path.as_ref() == Some(&p))) {
            self.activate(i, window, cx);
        }
        if recovered > 0 {
            self.flash(format!("Recovered unsaved changes in {recovered} file{}", plural(recovered)), cx);
        }
    }

    // ---- sidebar: context menu and file operations ----------------------------------------------

    fn show_sidebar_menu(&mut self, pos: Point<Pixels>, path: PathBuf, is_dir: bool, is_root: bool, cx: &mut Context<Self>) {
        let mut e = Vec::new();
        if is_dir {
            e.push(item("New File…", "", MenuAct::Sidebar(CtxAction::NewFile)));
            e.push(item("New Folder…", "", MenuAct::Sidebar(CtxAction::NewFolder)));
            e.push(item("Open in New Window", "", MenuAct::OpenInNewWindow(path.clone())));
            e.push(separator());
        }
        if !is_root {
            e.push(item("Rename…", "", MenuAct::Sidebar(CtxAction::Rename)));
        }
        e.push(item("Reveal in Finder", "", MenuAct::Reveal(path.clone())));
        e.push(item("Copy Path", "", MenuAct::CopyText(path.to_string_lossy().into_owned(), "Path copied")));
        if !is_root {
            e.push(separator());
            e.push(item("Move to Trash", "", MenuAct::Sidebar(CtxAction::Trash)));
        }
        self.ctx_menu = Some(CtxMenu { pos, path, is_dir, entries: e });
        cx.notify();
    }

    /// Right-click in the editor: what you can do with the selection and the file.
    fn show_editor_menu(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        use crate::editor as ed;
        let Some(editor) = self.active_editor().cloned() else { return };
        let (has_sel, path) = {
            let e = editor.read(cx);
            (!e.buffer.selected_text().is_empty(), e.path.clone())
        };
        let d = |a: Box<dyn gpui::Action>| MenuAct::Dispatch(a);
        let mut e = Vec::new();
        if has_sel {
            e.push(item("Cut", "⌘X", d(Box::new(ed::Cut))));
            e.push(item("Copy", "⌘C", d(Box::new(ed::Copy))));
        }
        e.push(item("Paste", "⌘V", d(Box::new(ed::Paste))));
        e.push(item("Select All", "⌘A", d(Box::new(ed::SelectAll))));
        e.push(separator());
        e.push(item("Undo", "⌘Z", d(Box::new(ed::Undo))));
        e.push(item("Redo", "⇧⌘Z", d(Box::new(ed::Redo))));
        e.push(separator());
        e.push(item("Find…", "⌘F", d(Box::new(ed::Find))));
        e.push(item("Find in Files…", "⇧⌘F", d(Box::new(FindInFiles))));
        if has_sel {
            e.push(item("Use Selection for Find", "⌘E", d(Box::new(ed::UseSelectionForFind))));
            e.push(item("Add Next Occurrence", "⌘D", d(Box::new(ed::AddNextOccurrence))));
            e.push(item("Select All Occurrences", "⌃⌘G", d(Box::new(ed::SelectAllOccurrences))));
        }
        e.push(separator());
        e.push(item("Toggle Comment", "⌘/", d(Box::new(ed::ToggleComment))));
        e.push(item("Indent", "⌘]", d(Box::new(ed::IndentLines))));
        e.push(item("Outdent", "⌘[", d(Box::new(ed::OutdentLines))));
        e.push(item("Duplicate Line", "⇧⌘D", d(Box::new(ed::DuplicateLine))));
        e.push(item("Delete Line", "⌃⇧K", d(Box::new(ed::DeleteLine))));
        e.push(item("Move Line Up", "⌃⌘↑", d(Box::new(ed::MoveLineUp))));
        e.push(item("Move Line Down", "⌃⌘↓", d(Box::new(ed::MoveLineDown))));
        e.push(item("Join Lines", "⌘J", d(Box::new(ed::JoinLines))));
        e.push(separator());
        if editor.read(cx).change_at_caret().is_some() {
            e.push(item("Stage Hunk", "", MenuAct::StageHunk));
            e.push(item("Revert Hunk", "", MenuAct::RevertHunk));
            e.push(separator());
        }
        if has_sel {
            e.push(item("Send Selection to Terminal", "", MenuAct::SendSelection));
        }
        if let Some(p) = &path {
            e.push(item("Send File Path to Terminal", "", MenuAct::SendPath(p.clone())));
            e.push(separator());
            e.push(item("Copy File Path", "", MenuAct::CopyText(p.to_string_lossy().into_owned(), "Path copied")));
            e.push(item("Reveal in Finder", "", MenuAct::Reveal(p.clone())));
        }
        self.ctx_menu = Some(CtxMenu { pos, path: path.unwrap_or_default(), is_dir: false, entries: e });
        cx.notify();
    }

    fn show_tab_menu(&mut self, pos: Point<Pixels>, i: usize, cx: &mut Context<Self>) {
        let Some(t) = self.tabs.get(i) else { return };
        let path = t.read(cx).path.clone();
        let mut e = vec![
            item("Close", "⌘W", MenuAct::CloseTab(i)),
            item("Close Others", "", MenuAct::CloseOthers(i)),
            item("Close Tabs to the Right", "", MenuAct::CloseRight(i)),
        ];
        if let Some(p) = path {
            e.push(separator());
            e.push(item("Copy Path", "", MenuAct::CopyText(p.to_string_lossy().into_owned(), "Path copied")));
            e.push(item("Reveal in Finder", "", MenuAct::Reveal(p.clone())));
            e.push(item("Send Path to Terminal", "", MenuAct::SendPath(p)));
        }
        self.ctx_menu = Some(CtxMenu { pos, path: PathBuf::new(), is_dir: false, entries: e });
        cx.notify();
    }

    fn run_menu(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.ctx_menu.take() else { return };
        let (path, is_dir) = (menu.path, menu.is_dir);
        let Some(act) = menu.entries.into_iter().nth(ix).and_then(|e| e.act) else { return };
        match act {
            MenuAct::Sidebar(a) => self.run_sidebar_action(a, path, is_dir, window, cx),
            MenuAct::Dispatch(action) => {
                if let Some(ed) = self.active_editor() {
                    let h = ed.read(cx).focus_handle(cx);
                    window.focus(&h);
                }
                window.dispatch_action(action, cx);
            }
            MenuAct::SendSelection => self.send_selection(window, cx),
            MenuAct::StageHunk => self.stage_hunk(cx),
            MenuAct::RevertHunk => self.revert_hunk(cx),
            MenuAct::SendPath(p) => {
                let rel = self.relative_to_root(&p);
                self.send_to_terminal(rel, true, window, cx);
            }
            MenuAct::CloseTab(i) => self.close_tab(i, window, cx),
            MenuAct::CloseOthers(i) => self.close_many(|j| j != i, window, cx),
            MenuAct::CloseRight(i) => self.close_many(|j| j > i, window, cx),
            MenuAct::CopyText(text, msg) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.flash(msg, cx);
            }
            MenuAct::Reveal(p) => cx.reveal_path(&p),
            MenuAct::OpenInNewWindow(p) => {
                crate::open_main_window(cx, Some(p), None);
            }
        }
        cx.notify();
    }

    /// Close every tab whose index matches, except ones with unsaved changes (those stay open).
    fn close_many(&mut self, which: impl Fn(usize) -> bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut kept_dirty = 0;
        for i in (0..self.tabs.len()).rev() {
            if !which(i) {
                continue;
            }
            if self.tabs[i].read(cx).buffer.is_dirty() {
                kept_dirty += 1;
            } else {
                self.remove_tab(i, window, cx);
            }
        }
        if kept_dirty > 0 {
            self.flash(format!("{kept_dirty} tab{} with unsaved changes left open", plural(kept_dirty)), cx);
        }
    }

    // ---- git commands from the palette ---------------------------------------------------

    /// Run a git operation in the background, say how it went, and refresh everything that shows git.
    fn git_run(&mut self, label: &'static str, op: impl FnOnce(&Path) -> mide_git::ops::OpResult + Send + 'static, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return self.flash("Open a folder first (⌘O)", cx) };
        self.flash(format!("{label}…"), cx);
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { op(&root) }).await;
            let _ = this.update(cx, |ws, cx| {
                match result {
                    Ok(_) => ws.flash(format!("{label}: done"), cx),
                    Err(e) => ws.flash(format!("{label}: {}", e.lines().next().unwrap_or("failed")), cx),
                }
                ws.refresh_git(cx);
                for editor in ws.tabs.clone() {
                    editor.update(cx, |ed, cx| ed.refresh_git_info(cx));
                }
                if let Some(v) = &ws.git_view {
                    v.update(cx, |v, cx| v.reload(cx));
                }
            });
        })
        .detach();
    }

    /// Operations that rewrite files must not run under unsaved edits.
    fn all_saved(&mut self, what: &str, cx: &mut Context<Self>) -> bool {
        let dirty = self.tabs.iter().any(|t| t.read(cx).buffer.is_dirty() && t.read(cx).path.is_some());
        if dirty {
            self.flash(format!("Save your files before you {what}"), cx);
        }
        !dirty
    }

    fn pick_branch(&mut self, pick: BranchPick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return self.flash("Open a folder first (⌘O)", cx) };
        if pick == BranchPick::Rebase && !self.all_saved("rebase", cx) {
            return;
        }
        let current = mide_git::ops::current_branch(&root).unwrap_or_default();
        let branches = match mide_git::ops::local_branches(&root) {
            Ok(b) => b,
            Err(e) => return self.flash(e, cx),
        };
        let items: Vec<Item> = branches
            .into_iter()
            .filter(|b| *b != current)
            .map(|b| Item { label: b.clone(), shortcut: String::new(), choice: Choice::Branch(b) })
            .collect();
        if items.is_empty() {
            return self.flash("There is no other local branch", cx);
        }
        let placeholder = match pick {
            BranchPick::Delete => "Delete which branch? (only if merged)",
            BranchPick::ForceDelete => "Delete which branch, even if unmerged?",
            BranchPick::Rebase => "Rebase the current branch onto…",
        };
        self.show_places(items, placeholder, window, cx);
        self.branch_pick = Some(pick);
    }

    fn picked_branch(&mut self, name: String, cx: &mut Context<Self>) {
        match self.branch_pick.take() {
            Some(BranchPick::Delete) => self.git_run("Delete branch", move |r| mide_git::ops::delete_branch(r, &name, false), cx),
            Some(BranchPick::ForceDelete) => self.git_run("Force delete branch", move |r| mide_git::ops::delete_branch(r, &name, true), cx),
            Some(BranchPick::Rebase) => self.git_run("Rebase", move |r| mide_git::ops::rebase(r, &name), cx),
            None => {}
        }
    }

    fn rename_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return self.flash("Open a folder first (⌘O)", cx) };
        match mide_git::ops::current_branch(&root) {
            Ok(name) => self.prompt_name(NameAction::RenameBranch(name.clone()), "New name for this branch", &name, window, cx),
            Err(e) => self.flash(e, cx),
        }
    }

    /// Abort whichever of a rebase or a merge is stopped part-way.
    fn abort_rebase_or_merge(&mut self, cx: &mut Context<Self>) {
        self.git_run("Abort", |r| mide_git::ops::rebase_abort(r).or_else(|_| mide_git::ops::merge_abort(r)), cx);
    }

    fn show_conflicts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return self.flash("Open a folder first (⌘O)", cx) };
        match mide_git::ops::conflicted_files(&root) {
            Ok(files) if !files.is_empty() => {
                let items = files.into_iter().map(|f| Item { choice: Choice::File(root.join(&f)), label: f, shortcut: "conflict".into() }).collect();
                self.show_places(items, "Files with conflicts", window, cx);
            }
            Ok(_) => self.flash("No conflicted files", cx),
            Err(e) => self.flash(e, cx),
        }
    }

    fn search_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return self.flash("Open a folder first (⌘O)", cx) };
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { mide_git::ops::history(&root, 5000) }).await;
            let _ = this.update_in(cx, |ws, window, cx| match result {
                Ok(commits) if !commits.is_empty() => {
                    let items = commits
                        .into_iter()
                        .map(|(hash, text)| Item { label: text, shortcut: hash[..hash.len().min(8)].to_owned(), choice: Choice::Commit(hash) })
                        .collect();
                    ws.show_places(items, "Search commits by message, author or date…", window, cx);
                }
                Ok(_) => ws.flash("No commits yet", cx),
                Err(e) => ws.flash(e, cx),
            });
        })
        .detach();
    }

    fn open_commit(&mut self, hash: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_git_visible(true, window, cx);
        if let Some(v) = &self.git_view {
            v.update(cx, |v, cx| v.reveal_commit(hash, cx));
        }
    }

    /// Stage only the selected lines (or the caret's line) of the file's changes.
    fn stage_lines(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(editor)) = (self.root.clone(), self.active_editor().cloned()) else { return };
        let (path, found, text) = {
            let ed = editor.read(cx);
            (ed.path.clone(), ed.changes_in_selection(), ed.buffer.text())
        };
        let Some((parts, base)) = found else { return self.flash("No changed lines in the selection", cx) };
        let Some(rel) = path.and_then(|p| p.strip_prefix(&root).ok().map(|r| r.to_string_lossy().into_owned())) else {
            return self.flash("This file is outside the project folder", cx);
        };
        // Last change first: applying one never moves the lines of those above it.
        let patches: Vec<String> = parts.iter().rev().map(|c| mide_git::fileinfo::hunk_patch(&rel, &base, &text, c)).collect();
        self.git_run("Stage lines", move |r| patches.iter().try_fold(String::new(), |_, p| mide_git::ops::stage_patch(r, p)), cx);
    }

    fn keep_conflict_side(&mut self, keep: mide_core::conflict::Keep, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        if !editor.update(cx, |ed, cx| ed.resolve_conflict(keep, cx)) {
            self.flash("Put the caret inside a conflict", cx);
        }
    }

    fn next_conflict(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        if !editor.update(cx, |ed, cx| ed.goto_next_conflict(cx)) {
            self.flash("No conflicts in this file", cx);
        }
    }

    /// Paste the working copy's diff into the terminal session (for an agent to review). Nothing
    /// runs until you press Enter there.
    fn send_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return self.flash("Open a folder first (⌘O)", cx) };
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { mide_git::ops::working_diff(&root) }).await;
            let _ = this.update_in(cx, |ws, window, cx| match result {
                Ok(diff) if diff.is_empty() => ws.flash("No changes to send", cx),
                Ok(diff) if diff.len() > 200_000 => ws.flash("The diff is too big to paste (over 200 KB)", cx),
                Ok(diff) => ws.send_to_terminal(format!("Here is my current diff:\n```diff\n{diff}\n```\n"), false, window, cx),
                Err(e) => ws.flash(e, cx),
            });
        })
        .detach();
    }

    /// Stage the changed hunk under the caret (only that hunk, not the whole file).
    fn stage_hunk(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(editor)) = (self.root.clone(), self.active_editor().cloned()) else { return };
        let (path, change, base, text) = {
            let ed = editor.read(cx);
            let Some((c, base)) = ed.change_at_caret() else {
                return self.flash("No change at the caret", cx);
            };
            let Some(p) = ed.path.clone() else { return };
            (p, c, base, ed.buffer.text())
        };
        let Ok(rel) = path.strip_prefix(&root).map(|r| r.to_string_lossy().into_owned()) else {
            return self.flash("This file is outside the project folder", cx);
        };
        let patch = mide_git::fileinfo::hunk_patch(&rel, &base, &text, &change);
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { mide_git::ops::stage_patch(&root, &patch) }).await;
            let _ = this.update(cx, |ws, cx| {
                match r {
                    Ok(_) => ws.flash("Staged hunk", cx),
                    Err(e) => ws.flash(format!("Cannot stage hunk: {e}"), cx),
                }
                editor.update(cx, |ed, cx| ed.refresh_git_info(cx));
                ws.refresh_git(cx);
                if let Some(v) = &ws.git_view {
                    v.update(cx, |v, cx| v.reload(cx));
                }
            });
        })
        .detach();
    }

    fn revert_hunk(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        let Some((c, _)) = editor.read(cx).change_at_caret() else {
            return self.flash("No change at the caret", cx);
        };
        editor.update(cx, |ed, cx| ed.revert_change(&c, cx));
        self.flash("Reverted hunk (undo with ⌘Z)", cx);
    }

    fn relative_to_root(&self, p: &Path) -> String {
        match self.root.as_deref().and_then(|r| p.strip_prefix(r).ok()) {
            Some(rel) => rel.to_string_lossy().into_owned(),
            None => p.to_string_lossy().into_owned(),
        }
    }

    /// Type `text` into the active terminal session (pasted, so it is never executed).
    /// `as_path` marks a file reference, written as `@path` for Claude and Copilot sessions.
    fn send_to_terminal(&mut self, text: String, as_path: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.terminals.get(self.active_term) else {
            return self.flash("Open a terminal session first (⌃` or ⌘⇧T)", cx);
        };
        let ai = {
            let n = session.name.to_lowercase();
            n.contains("claude") || n.contains("copilot")
        };
        let payload = if as_path && ai { format!("@{text} ") } else if as_path { format!("{text} ") } else { text };
        let view = session.view.clone();
        view.update(cx, |v, _| v.paste_text(&payload));
        self.show_term = true;
        self.show_git = false;
        let h = view.read(cx).focus_handle(cx);
        window.focus(&h);
        cx.notify();
    }

    /// The selection with where it came from, e.g. `src/main.rs:10-14` and a fenced block.
    fn send_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        let (text, header) = {
            let ed = editor.read(cx);
            let text = ed.buffer.selected_text();
            let sel = ed.buffer.selections().last().copied();
            let lines = sel.map(|s| (ed.buffer.line_col(s.start()).0 + 1, ed.buffer.line_col(s.end()).0 + 1));
            let name = ed.path.as_ref().map(|p| self.relative_to_root(p)).unwrap_or_else(|| ed.title());
            let header = match lines {
                Some((a, b)) if a != b => format!("{name}:{a}-{b}"),
                Some((a, _)) => format!("{name}:{a}"),
                None => name,
            };
            (text, header)
        };
        if text.is_empty() {
            return self.flash("Select some text first", cx);
        }
        self.send_to_terminal(format!("{header}\n```\n{text}\n```\n"), false, window, cx);
    }

    fn run_sidebar_action(&mut self, action: CtxAction, path: PathBuf, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        let dir = if is_dir { path.clone() } else { path.parent().map(Path::to_owned).unwrap_or_default() };
        match action {
            CtxAction::NewFile => self.prompt_name(NameAction::NewFile(dir), "New file name (folders/ allowed)", "", window, cx),
            CtxAction::NewFolder => self.prompt_name(NameAction::NewFolder(dir), "New folder name", "", window, cx),
            CtxAction::Rename => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.prompt_name(NameAction::Rename(path), "New name", &name, window, cx);
            }
            CtxAction::Trash => self.trash(&path, window, cx),
        }
    }

    fn prompt_name(&mut self, action: NameAction, placeholder: &str, initial: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(false);
        self.pending_name = Some(action);
        self.open_palette(
            PaletteKind::Name { placeholder: placeholder.to_owned(), initial: initial.to_owned() },
            window,
            cx,
        );
    }

    /// A relative name with no empty parts, `..`, or absolute prefix.
    fn valid_relative(name: &str) -> Option<PathBuf> {
        let name = name.trim().trim_matches('/');
        if name.is_empty() {
            return None;
        }
        let mut out = PathBuf::new();
        for part in name.split('/') {
            if part.is_empty() || part == "." || part == ".." {
                return None;
            }
            out.push(part);
        }
        Some(out)
    }

    fn apply_name(&mut self, action: NameAction, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if let NameAction::RenameBranch(old) = &action {
            let old = old.clone();
            return self.git_run("Rename branch", move |r| mide_git::ops::rename_branch(r, &old, &text), cx);
        }
        let Some(rel) = Self::valid_relative(&text) else {
            return self.flash("That is not a valid name", cx);
        };
        match action {
            NameAction::RenameBranch(_) => {}
            NameAction::NewFile(dir) => {
                let path = dir.join(&rel);
                if path.exists() {
                    return self.flash(format!("{} already exists", rel.display()), cx);
                }
                let made = path
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|()| std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map(drop));
                match made {
                    Ok(()) => {
                        self.refresh_around(&path);
                        self.open_file(&path, window, cx);
                    }
                    Err(e) => self.flash(format!("Cannot create {}: {e}", rel.display()), cx),
                }
            }
            NameAction::NewFolder(dir) => {
                let path = dir.join(&rel);
                if path.exists() {
                    return self.flash(format!("{} already exists", rel.display()), cx);
                }
                match std::fs::create_dir_all(&path) {
                    Ok(()) => {
                        self.refresh_around(&path);
                        if let Some(t) = self.tree.as_mut() {
                            if !t.is_expanded(&path) {
                                let _ = t.toggle(&path);
                            }
                        }
                    }
                    Err(e) => self.flash(format!("Cannot create {}: {e}", rel.display()), cx),
                }
            }
            NameAction::Rename(old) => {
                if rel.components().count() != 1 {
                    return self.flash("A name cannot contain “/”", cx);
                }
                let new = old.with_file_name(&rel);
                if new == old {
                    return;
                }
                if new.exists() {
                    return self.flash(format!("{} already exists", rel.display()), cx);
                }
                if let Err(e) = std::fs::rename(&old, &new) {
                    return self.flash(format!("Cannot rename: {e}"), cx);
                }
                // Open tabs follow the file (and keep their unsaved edits).
                for t in self.tabs.clone() {
                    let moved = t.read(cx).path.as_ref().and_then(|p| p.strip_prefix(&old).ok().map(|r| new.join(r)));
                    if let Some(np) = moved {
                        if let (Some(store), Some(root), Some(op)) = (&self.store, &self.root, &t.read(cx).path) {
                            store.clear_backup(root, op);
                        }
                        self.backup_revs.remove(&t.entity_id());
                        t.update(cx, |ed, cx| ed.set_path(np, cx));
                    }
                }
                self.refresh_around(&old);
                self.refresh_around(&new);
                self.refresh_git(cx);
                self.flash(format!("Renamed to {}", rel.display()), cx);
            }
        }
    }

    /// Re-read the folder that contains `path` so the sidebar shows the change now.
    fn refresh_around(&mut self, path: &Path) {
        if let Some(t) = self.tree.as_mut() {
            for a in path.ancestors().skip(1) {
                t.refresh(a);
                if Some(a) == self.root.as_deref() {
                    break;
                }
            }
            let _ = t.reveal(path);
        }
    }

    fn trash(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let affected: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.read(cx).path.as_ref().is_some_and(|p| p.starts_with(path)))
            .map(|(i, _)| i)
            .collect();
        if affected.iter().any(|&i| self.tabs[i].read(cx).buffer.is_dirty()) {
            return self.flash("It has unsaved changes in an open tab: save or close it first", cx);
        }
        let script = format!(
            "tell application \"Finder\" to delete POSIX file \"{}\"",
            path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")
        );
        match std::process::Command::new("osascript").arg("-e").arg(script).output() {
            Ok(o) if o.status.success() => {
                for i in affected.into_iter().rev() {
                    self.remove_tab(i, window, cx);
                }
                self.refresh_around(path);
                self.refresh_git(cx);
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.flash(format!("Moved {name} to the Trash"), cx);
            }
            Ok(o) => self.flash(format!("Cannot move to Trash: {}", String::from_utf8_lossy(&o.stderr).trim()), cx),
            Err(e) => self.flash(format!("Cannot move to Trash: {e}"), cx),
        }
    }

    fn render_ctx_menu(&self, viewport: gpui::Size<Pixels>, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let menu = self.ctx_menu.as_ref()?;
        // Keep the menu on screen: flip up/left when it would run off the window.
        let height: f32 = menu.entries.iter().map(|e| if e.act.is_some() { 24.0 } else { 9.0 }).sum::<f32>() + 8.0;
        let width = 240.0;
        let x = f32::from(menu.pos.x).min(f32::from(viewport.width) - width - 4.0).max(4.0);
        let y = f32::from(menu.pos.y).min(f32::from(viewport.height) - height - 4.0).max(4.0);
        let rows = menu
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                if e.act.is_none() {
                    return div().h(px(9.)).flex().items_center().child(div().h(px(1.)).w_full().mx(px(8.)).bg(rgb(ui().pal_border))).into_any_element();
                }
                div()
                    .id(("ctx", i))
                    .h(px(24.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.))
                    .cursor_pointer()
                    .hover(|h| h.bg(rgb(ui().pal_selected)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.run_menu(i, window, cx)))
                    .child(e.label.clone())
                    .child(div().text_size(px(11.)).text_color(rgb(ui().pal_muted)).child(e.hint))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.ctx_menu = None;
                    cx.notify();
                }))
                .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                    this.ctx_menu = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(width))
                        .py(px(4.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgb(ui().pal_border))
                        .bg(rgb(ui().pal_bg))
                        .text_color(rgb(ui().pal_text))
                        .text_size(px(12.))
                        .shadow_lg()
                        // A press on the menu itself must not reach the dismiss-on-click backdrop,
                        // or the menu is gone before the click on an entry completes.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .children(rows),
                ),
        )
    }

    fn flash(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.message = Some(msg.into());
        self.message_gen += 1;
        let generation = self.message_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = this.update(cx, |ws, cx| {
                if ws.message_gen == generation {
                    ws.message = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn active_editor(&self) -> Option<&Entity<EditorView>> {
        self.tabs.get(self.active)
    }

    // ---- tabs ----------------------------------------------------------------------

    pub fn open_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        if let Some(i) = self.tabs.iter().position(|t| t.read(cx).path.as_deref() == Some(path.as_path())) {
            self.activate(i, window, cx);
            return;
        }
        let buffer = match Buffer::open(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "binary file" => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.flash(format!("{name} is a binary file: mide only opens text"), cx);
                return;
            }
            Err(e) => {
                self.flash(format!("Cannot open {}: {e}", path.display()), cx);
                return;
            }
        };
        if buffer.is_lossy() {
            self.flash("File is not valid UTF-8: opened read-only-ish (saving is disabled)", cx);
        }
        let (syntaxes, theme) = (self.syntaxes.clone(), self.theme.clone());
        let p = path.clone();
        let editor = cx.new(|cx| EditorView::new(buffer, Some(p), syntaxes, theme, cx));
        self.add_tab(editor.clone(), window, cx);
        self.lsp_sync(&editor, cx);
        if let Some(t) = self.tree.as_mut() {
            let _ = t.reveal(&path);
        }
        if let Some(ix) = self.sidebar_rows().iter().position(|r| r.path == path) {
            self.sidebar_scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn add_tab(&mut self, editor: Entity<EditorView>, window: &mut Window, cx: &mut Context<Self>) {
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&editor, window, |ws, ed, ev: &EditorEvent, window, cx| match ev {
            EditorEvent::ContextMenu(pos) => ws.show_editor_menu(*pos, cx),
            EditorEvent::TextChanged => ws.lsp_changed(ed, cx),
            EditorEvent::Saved => ws.lsp_saved(ed, cx),
            EditorEvent::CmdClick(at) => ws.cmd_click(ed, *at, window, cx),
            EditorEvent::Focused => ws.pane_focused(ed, window, cx),
            EditorEvent::CompletionWanted(seq) => ws.request_completions(ed, *seq, cx),
            EditorEvent::HoverWanted(at) => ws.request_hover(ed, *at, cx),
        })
        .detach();
        let root = self.root.clone();
        let (wrap, minimap) = (self.layout.soft_wrap, self.layout.minimap);
        editor.update(cx, |ed, cx| {
            ed.set_repo(root, cx);
            ed.set_wrap(wrap, cx);
            ed.set_minimap(minimap, cx);
        });
        self.tabs.push(editor);
    }

    /// Move a tab (drag and drop) so it ends up at index `to`; the active tab stays active.
    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let active_id = self.tabs.get(self.active).map(|t| t.entity_id());
        let t = self.tabs.remove(from);
        self.tabs.insert(to, t);
        if let Some(id) = active_id {
            self.active = self.tabs.iter().position(|t| t.entity_id() == id).unwrap_or(0);
        }
        cx.notify();
    }

    fn activate(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i >= self.tabs.len() {
            return;
        }
        // Choosing the file shown in the other pane swaps the two, so both stay on screen.
        if let Some((other, left)) = self.other_pane {
            if other == self.tabs[i].entity_id() && i != self.active {
                self.other_pane = self.tabs.get(self.active).map(|t| (t.entity_id(), left));
            }
        }
        self.active = i;
        self.tabs_scroll.scroll_to_item(i);
        self.pending_discard = None;
        let handle = self.tabs[i].read(cx).focus_handle(cx);
        window.focus(&handle);
        cx.notify();
    }

    fn close_active(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_has_focus(window, cx) {
            self.close_session(self.active_term, false, window, cx);
        } else {
            self.close_tab(self.active, window, cx);
        }
    }

    /// Close tab `i`. A tab with unsaved changes needs a second request.
    fn close_tab(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.tabs.get(i).cloned() else { return };
        let id = editor.entity_id();
        if editor.read(cx).buffer.is_dirty() && self.pending_discard != Some(id) {
            self.pending_discard = Some(id);
            self.flash("Unsaved changes: click × or press ⌘W again to discard them", cx);
            return;
        }
        self.remove_tab(i, window, cx);
    }

    /// Close tab `i` without asking: the caller already dealt with unsaved changes.
    fn remove_tab(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i >= self.tabs.len() {
            return;
        }
        let editor = self.tabs[i].clone();
        if let (Some(store), Some(root), Some(path)) = (&self.store, &self.root, &editor.read(cx).path) {
            store.clear_backup(root, path);
        }
        self.backup_revs.remove(&editor.entity_id());
        self.lsp_closed(&editor, cx);
        self.pending_discard = None;
        self.tabs.remove(i);
        if i < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1).min(self.tabs.len().saturating_sub(1));
        }
        if self.tabs.is_empty() {
            window.focus(&self.focus_handle);
        } else {
            self.activate(self.active, window, cx);
        }
        cx.notify();
    }

    // ---- split panes -----------------------------------------------------------------------

    /// ⌥⌘\\: show a second file beside this one; again to go back to one pane.
    fn split_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.other_pane.take().is_some() {
            return cx.notify();
        }
        if self.tabs.len() < 2 {
            return self.flash("Open a second file to split the view", cx);
        }
        let current = self.tabs[self.active].entity_id();
        let next = if self.active > 0 { self.active - 1 } else { 1 };
        // The current file moves to the right; its neighbour takes the focus on the left.
        self.other_pane = Some((current, false));
        self.active = next;
        self.activate(next, window, cx);
    }

    /// A click in the other pane makes it the active one, without moving either file.
    fn pane_focused(&mut self, editor: &Entity<EditorView>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((other, left)) = self.other_pane else { return };
        if other != editor.entity_id() {
            return;
        }
        let Some(i) = self.tabs.iter().position(|t| t.entity_id() == other) else { return };
        self.other_pane = self.tabs.get(self.active).map(|t| (t.entity_id(), !left));
        self.active = i;
        self.activate(i, window, cx);
    }

    /// The editor area: one pane, or two side by side.
    fn render_editors(&self) -> Option<gpui::Div> {
        let active = self.active_editor()?;
        let other = self
            .other_pane
            .and_then(|(id, left)| Some((self.tabs.iter().find(|t| t.entity_id() == id && id != active.entity_id())?, left)));
        let pane = |ed: &Entity<EditorView>| div().flex_1().min_w_0().h_full().child(ed.clone());
        Some(match other {
            None => div().flex_1().min_h_0().child(active.clone()),
            Some((other, left)) => {
                let focused = pane(active).border_t_2().border_color(rgb(ui().accent));
                let rest = pane(other).border_t_2().border_color(rgb(ui().pane_border));
                let (first, second) = if left { (rest, focused) } else { (focused, rest) };
                div().flex_1().min_h_0().flex().child(first).child(div().w(px(1.)).h_full().bg(rgb(ui().pane_border))).child(second)
            }
        })
    }

    // ---- language servers ----------------------------------------------------------------

    fn lsp_enabled(&self) -> bool {
        self.config.language_servers && std::env::var_os("MIDE_LSP").is_none_or(|v| v != "0")
    }

    /// Make the right server know this file's current text: start the server if needed, open the
    /// file there, or send the new version. Files without a server (or too big) are left alone.
    fn lsp_sync(&mut self, editor: &Entity<EditorView>, cx: &mut Context<Self>) {
        if !self.lsp_enabled() {
            return;
        }
        let ed = editor.read(cx);
        let Some(path) = ed.path.clone() else { return };
        let Some((key, spec)) = lsp::Hub::key_for(&path, self.root.as_deref(), &ed.syntax_name) else { return };
        let Some(text) = ed.lsp_text() else { return };
        self.lsp.ensure_started(&key, &spec, self.config.server_overrides.get(spec.key));
        // While the server is still starting, `on_lsp` opens every file once it is ready.
        if let Some(client) = self.lsp.client(&key) {
            if client.is_open(&path) {
                client.did_change(&path, &text);
            } else {
                client.did_open(&path, spec.language_id, &text);
                let known = self.lsp.diagnostics_for(&path);
                editor.update(cx, |ed, cx| ed.set_diagnostics(known, cx));
            }
        }
    }

    /// The text changed: send it after a short pause in typing.
    fn lsp_changed(&mut self, editor: &Entity<EditorView>, cx: &mut Context<Self>) {
        if !self.lsp_enabled() || editor.read(cx).path.is_none() {
            return;
        }
        let id = editor.entity_id();
        let generation = self.lsp_sync_gen.get(&id).copied().unwrap_or(0) + 1;
        self.lsp_sync_gen.insert(id, generation);
        let editor = editor.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
            let _ = this.update(cx, |ws, cx| {
                if ws.lsp_sync_gen.get(&id) == Some(&generation) {
                    ws.lsp_sync(&editor, cx);
                }
            });
        })
        .detach();
    }

    /// Saved: flush the text now, then say so (servers like rust-analyzer check on save).
    fn lsp_saved(&mut self, editor: &Entity<EditorView>, cx: &mut Context<Self>) {
        self.lsp_sync(editor, cx);
        let ed = editor.read(cx);
        let Some(path) = ed.path.clone() else { return };
        if let Some((key, _)) = lsp::Hub::key_for(&path, self.root.as_deref(), &ed.syntax_name) {
            if let Some(client) = self.lsp.client(&key) {
                client.did_save(&path);
            }
        }
    }

    /// The tab closed: the server can forget the file.
    fn lsp_closed(&mut self, editor: &Entity<EditorView>, cx: &mut Context<Self>) {
        self.lsp_sync_gen.remove(&editor.entity_id());
        let ed = editor.read(cx);
        let Some(path) = ed.path.clone() else { return };
        if let Some((key, _)) = lsp::Hub::key_for(&path, self.root.as_deref(), &ed.syntax_name) {
            if let Some(client) = self.lsp.client(&key) {
                if client.is_open(&path) {
                    client.did_close(&path);
                }
            }
        }
        self.lsp.forget(&path);
    }

    /// A message from a language server thread.
    fn on_lsp(&mut self, msg: lsp::Msg, cx: &mut Context<Self>) {
        match msg {
            lsp::Msg::Ready(key, result) => {
                if let Some(problem) = self.lsp.ready(key.clone(), result) {
                    self.flash(problem, cx);
                    return;
                }
                // Open every file that was waiting for this server.
                for editor in self.tabs.clone() {
                    let belongs = {
                        let ed = editor.read(cx);
                        ed.path
                            .as_deref()
                            .and_then(|p| lsp::Hub::key_for(p, self.root.as_deref(), &ed.syntax_name))
                            .is_some_and(|(k, _)| k == key)
                    };
                    if belongs {
                        self.lsp_sync(&editor, cx);
                    }
                }
            }
            lsp::Msg::Event(key, event) => {
                if let Some(path) = self.lsp.event(&key, event) {
                    let list = self.lsp.diagnostics_for(&path);
                    if let Some(editor) = self.tabs.iter().find(|t| t.read(cx).path.as_deref() == Some(path.as_path())).cloned() {
                        editor.update(cx, |ed, cx| ed.set_diagnostics(list, cx));
                    }
                }
                cx.notify();
            }
        }
    }

    /// ⌘-click: go to the definition of the symbol clicked, or, in a file no language server handles,
    /// add a cursor there (what ⌘-click did before language servers).
    fn cmd_click(&mut self, editor: &Entity<EditorView>, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let has_server = {
            let ed = editor.read(cx);
            self.lsp_enabled()
                && ed.path.as_deref().and_then(|p| lsp::Hub::key_for(p, self.root.as_deref(), &ed.syntax_name)).is_some()
        };
        if has_server {
            editor.update(cx, |ed, cx| ed.goto_offset(at, cx));
            self.go_to_definition(window, cx);
        } else {
            editor.update(cx, |ed, cx| ed.add_cursor_at(at, cx));
        }
    }

    /// F12: ask the server where the symbol under the caret is defined and go there.
    fn go_to_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        let (path, pos, syntax) = {
            let ed = editor.read(cx);
            (ed.path.clone(), ed.caret_lsp_position(), ed.syntax_name.clone())
        };
        let Some(path) = path else { return };
        let Some((key, _)) = lsp::Hub::key_for(&path, self.root.as_deref(), &syntax) else {
            return self.flash(format!("No language server for {syntax} files"), cx);
        };
        if !self.lsp_enabled() {
            return self.flash("Language servers are off ([workspace] language_servers in config.toml)", cx);
        }
        self.lsp_sync(&editor, cx); // the server must see exactly what is on screen
        let Some(client) = self.lsp.client(&key) else {
            let why = if self.lsp.is_starting(&key) { "The language server is still starting: try again in a moment" } else { "No language server is running for this file" };
            return self.flash(why, cx);
        };
        let (tx, rx) = async_channel::bounded(1);
        client.definition(&path, pos, move |r| {
            let _ = tx.send_blocking(r);
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update_in(cx, |ws, window, cx| ws.finish_definition(result, window, cx));
        })
        .detach();
    }

    /// The running server for an editor's file, after sending it the current text.
    fn lsp_for(&mut self, editor: &Entity<EditorView>, cx: &mut Context<Self>) -> Option<(Arc<mide_lsp::Client>, PathBuf)> {
        if !self.lsp_enabled() {
            return None;
        }
        let (path, syntax) = {
            let ed = editor.read(cx);
            (ed.path.clone()?, ed.syntax_name.clone())
        };
        let (key, _) = lsp::Hub::key_for(&path, self.root.as_deref(), &syntax)?;
        self.lsp_sync(editor, cx);
        let client = self.lsp.client(&key)?;
        client.is_open(&path).then_some((client, path))
    }

    /// The active file's server, or a message saying why there is none.
    fn lsp_for_active(&mut self, cx: &mut Context<Self>) -> Option<(Entity<EditorView>, Arc<mide_lsp::Client>, PathBuf)> {
        let editor = self.active_editor().cloned()?;
        match self.lsp_for(&editor, cx) {
            Some((client, path)) => Some((editor, client, path)),
            None => {
                self.flash("No language server is ready for this file", cx);
                None
            }
        }
    }

    fn request_completions(&mut self, editor: &Entity<EditorView>, seq: u64, cx: &mut Context<Self>) {
        let Some((client, path)) = self.lsp_for(editor, cx) else { return };
        if !client.supports("completionProvider") {
            return;
        }
        let at = editor.read(cx).caret_lsp_position();
        let (tx, rx) = async_channel::bounded(1);
        client.completion(&path, at, move |r| {
            let _ = tx.send_blocking(r);
        });
        let editor = editor.downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(items)) = rx.recv().await {
                let _ = editor.update(cx, |ed, cx| ed.show_completions(seq, items, cx));
            }
        })
        .detach();
    }

    fn request_hover(&mut self, editor: &Entity<EditorView>, offset: usize, cx: &mut Context<Self>) {
        let Some((client, path)) = self.lsp_for(editor, cx) else { return };
        if !client.supports("hoverProvider") {
            return;
        }
        let at = editor.read(cx).lsp_position(offset);
        let (tx, rx) = async_channel::bounded(1);
        client.hover(&path, at, move |r| {
            let _ = tx.send_blocking(r);
        });
        let editor = editor.downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(text))) = rx.recv().await {
                let _ = editor.update(cx, |ed, cx| ed.show_hover(offset, text, cx));
            }
        })
        .detach();
    }

    fn go_to_symbol(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, client, path)) = self.lsp_for_active(cx) else { return };
        let (tx, rx) = async_channel::bounded(1);
        client.symbols(&path, move |r| {
            let _ = tx.send_blocking(r);
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update_in(cx, |ws, window, cx| match result {
                Ok(symbols) if !symbols.is_empty() => {
                    let items = symbols
                        .into_iter()
                        .map(|s| Item {
                            label: format!("{}{}", "    ".repeat(s.depth), s.name),
                            shortcut: mide_lsp::types::symbol_kind(s.kind).to_owned(),
                            choice: Choice::Location(path.clone(), s.position),
                        })
                        .collect();
                    ws.show_places(items, "Go to symbol…", window, cx);
                }
                Ok(_) => ws.flash("No symbols in this file", cx),
                Err(e) => ws.flash(format!("Go to symbol: {e}"), cx),
            });
        })
        .detach();
    }

    fn find_references(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((editor, client, path)) = self.lsp_for_active(cx) else { return };
        let at = editor.read(cx).caret_lsp_position();
        let (tx, rx) = async_channel::bounded(1);
        client.references(&path, at, move |r| {
            let _ = tx.send_blocking(r);
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update_in(cx, |ws, window, cx| match result {
                Ok(found) if !found.is_empty() => {
                    let items = found.into_iter().take(500).map(|l| ws.place_item(&l.path, l.range.start, None)).collect();
                    ws.show_places(items, "References", window, cx);
                }
                Ok(_) => ws.flash("No references found", cx),
                Err(e) => ws.flash(format!("Find references: {e}"), cx),
            });
        })
        .detach();
    }

    fn show_problems(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let problems = self.lsp.all_problems();
        if problems.is_empty() {
            return self.flash("No problems reported", cx);
        }
        let items = problems
            .into_iter()
            .take(500)
            .map(|(path, d)| {
                let mark = match d.severity {
                    mide_lsp::Severity::Error => "✗",
                    mide_lsp::Severity::Warning => "⚠",
                    _ => "•",
                };
                let text = format!("{mark} {}", d.message.lines().next().unwrap_or(""));
                self.place_item(&path, d.range.start, Some(text))
            })
            .collect();
        self.show_places(items, "Problems", window, cx);
    }

    /// A palette row for a place: `text` (or the source line) with `file:line` at the right.
    fn place_item(&self, path: &Path, at: mide_lsp::types::Position, text: Option<String>) -> Item {
        let text = text.unwrap_or_else(|| {
            use std::io::BufRead;
            std::fs::File::open(path)
                .ok()
                .and_then(|f| std::io::BufReader::new(f).lines().nth(at.line as usize))
                .and_then(Result::ok)
                .map(|l| l.trim().to_owned())
                .unwrap_or_default()
        });
        Item {
            label: text,
            shortcut: format!("{}:{}", self.relative_to_root(path), at.line + 1),
            choice: Choice::Location(path.to_path_buf(), at),
        }
    }

    fn show_places(&mut self, items: Vec<Item>, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(false);
        self.open_palette(PaletteKind::Places { items, placeholder }, window, cx);
    }

    fn go_to_place(&mut self, path: &Path, at: mide_lsp::types::Position, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file(path, window, cx);
        if let Some(ed) = self.active_editor().cloned() {
            ed.update(cx, |ed, cx| {
                let offset = ed.offset_from_lsp(at);
                ed.goto_offset(offset, cx);
            });
        }
    }

    fn rename_symbol(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((editor, _, _)) = self.lsp_for_active(cx) else { return };
        let (word, at) = {
            let ed = editor.read(cx);
            (ed.word_at_caret(), ed.caret_lsp_position())
        };
        if word.is_empty() {
            return self.flash("Put the caret on a name to rename it", cx);
        }
        self.close_palette(false);
        self.open_palette(PaletteKind::Name { placeholder: format!("Rename “{word}” to…"), initial: word }, window, cx);
        self.pending_rename = Some((editor, at));
    }

    fn rename_to(&mut self, editor: Entity<EditorView>, at: mide_lsp::types::Position, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, path)) = self.lsp_for(&editor, cx) else { return };
        let (tx, rx) = async_channel::bounded(1);
        client.rename(&path, at, &name, move |r| {
            let _ = tx.send_blocking(r);
        });
        // The edit only fits the text it was computed from.
        let before: Vec<(EntityId, String)> = self.tabs.iter().map(|t| (t.entity_id(), t.read(cx).text())).collect();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update(cx, |ws, cx| match result {
                Err(e) => ws.flash(format!("Rename: {e}"), cx),
                Ok(edit) if edit.is_empty() => ws.flash("Nothing to rename here", cx),
                Ok(edit) => {
                    let moved = ws.tabs.iter().any(|t| before.iter().any(|(id, text)| *id == t.entity_id() && *text != t.read(cx).text()));
                    if moved {
                        return ws.flash("Rename cancelled: the text changed while the server was working", cx);
                    }
                    ws.apply_workspace_edit(edit, cx);
                }
            });
        })
        .detach();
    }

    /// Apply a rename: open files are edited (and left unsaved, one undo step each), others are
    /// changed on disk. Nothing outside the open folder is touched.
    fn apply_workspace_edit(&mut self, edit: mide_lsp::WorkspaceEdit, cx: &mut Context<Self>) {
        let root = self.root.clone();
        if let Some((outside, _)) = edit.iter().find(|(p, _)| {
            root.as_ref().is_some_and(|r| !p.starts_with(r)) && !self.tabs.iter().any(|t| t.read(cx).path.as_deref() == Some(p))
        }) {
            return self.flash(format!("Rename refused: it would change {} outside this folder", outside.display()), cx);
        }
        let (mut open, mut written, mut failed) = (0, 0, Vec::new());
        for (path, edits) in edit {
            if let Some(tab) = self.tabs.iter().find(|t| t.read(cx).path.as_deref() == Some(path.as_path())).cloned() {
                tab.update(cx, |ed, cx| ed.apply_lsp_edits(&edits, cx));
                open += 1;
                continue;
            }
            let result = Buffer::open(&path).and_then(|mut b| {
                let ranges = lsp::edit_ranges(&b, &edits);
                b.replace_ranges(ranges);
                b.save(&path)
            });
            match result {
                Ok(()) => written += 1,
                Err(e) => failed.push(format!("{}: {e}", path.display())),
            }
        }
        match failed.first() {
            Some(e) => self.flash(format!("Rename was only partly applied. {e}"), cx),
            None => self.flash(format!("Renamed: {open} open file(s) to save, {written} changed on disk"), cx),
        }
    }

    fn finish_definition(&mut self, result: Result<Vec<mide_lsp::Location>, String>, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Err(e) => self.flash(format!("Go to definition: {e}"), cx),
            Ok(found) if found.is_empty() => self.flash("No definition found", cx),
            Ok(found) => {
                let first = found[0].clone();
                self.open_file(&first.path, window, cx);
                if let Some(ed) = self.active_editor().cloned() {
                    ed.update(cx, |ed, cx| {
                        let at = ed.offset_from_lsp(first.range.start);
                        ed.goto_offset(at, cx);
                    });
                }
                if found.len() > 1 {
                    self.flash(format!("{} definitions found; went to the first", found.len()), cx);
                }
            }
        }
    }

    fn goto_problem(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        if !editor.update(cx, |ed, cx| ed.goto_diagnostic(forward, cx)) {
            self.flash("No problems in this file", cx);
        }
    }

    /// What the status bar adds for language servers: problem counts, progress, the message under the caret.
    fn lsp_status(&self, ed: &EditorView) -> String {
        let mut parts = Vec::new();
        let totals = lsp::summary(self.lsp.totals());
        if !totals.is_empty() {
            parts.push(totals);
        }
        if let Some((server, text)) = &self.lsp.progress {
            parts.push(format!("{server}: {text}"));
        }
        if let Some(d) = ed.diagnostic_at_caret() {
            parts.push(d.message.lines().next().unwrap_or("").to_owned());
        }
        parts.join("   ")
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate((self.active + 1) % self.tabs.len(), window, cx);
        }
    }

    fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate((self.active + self.tabs.len() - 1) % self.tabs.len(), window, cx);
        }
    }

    fn new_file(&mut self, _: &NewFile, window: &mut Window, cx: &mut Context<Self>) {
        let (syntaxes, theme) = (self.syntaxes.clone(), self.theme.clone());
        let editor = cx.new(|cx| EditorView::new(Buffer::default(), None, syntaxes, theme, cx));
        self.add_tab(editor, window, cx);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn save_as(&mut self, _: &SaveAs, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        let (dir, name) = {
            let ed = editor.read(cx);
            let dir = ed
                .path
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_owned)
                .or_else(|| self.root.clone())
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("/"));
            (dir, ed.title())
        };
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update_in(cx, |ws, window, cx| ws.finish_save_as(editor, path, window, cx));
            }
        })
        .detach();
    }

    fn finish_save_as(&mut self, editor: Entity<EditorView>, path: PathBuf, _: &mut Window, cx: &mut Context<Self>) {
        let canon = path.parent().and_then(|d| d.canonicalize().ok()).zip(path.file_name()).map(|(d, n)| d.join(n));
        let path = canon.unwrap_or(path);
        let taken = self
            .tabs
            .iter()
            .any(|t| t.entity_id() != editor.entity_id() && t.read(cx).path.as_deref() == Some(path.as_path()));
        if taken {
            self.flash("That file is already open in another tab: close it first", cx);
            return;
        }
        let old = editor.read(cx).path.clone();
        match editor.update(cx, |ed, cx| ed.save_as(path.clone(), cx)) {
            Ok(()) => {
                if let (Some(store), Some(root), Some(old)) = (&self.store, &self.root, old) {
                    store.clear_backup(root, &old);
                }
                if let Some(t) = self.tree.as_mut() {
                    if let Some(dir) = path.parent() {
                        t.refresh(dir);
                    }
                    let _ = t.reveal(&path);
                }
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.flash(format!("Saved {name}"), cx);
                self.refresh_git(cx);
                self.persist_session(cx);
            }
            Err(e) => self.flash(e, cx),
        }
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else { return };
        if editor.read(cx).path.is_none() {
            return self.save_as(&SaveAs, window, cx);
        }
        let result = editor.update(cx, |ed, cx| ed.save(cx).map(|()| ed.title()));
        let saved_path = editor.read(cx).path.clone();
        match result {
            Ok(name) => {
                self.flash(format!("Saved {name}"), cx);
                editor.update(cx, |ed, cx| ed.refresh_git_info(cx));
                let saved_path_is_keymap = saved_path.is_some() && saved_path == crate::keymap::path();
                let is_config = saved_path.is_some_and(|p| {
                    Some(&p) == config::global_path().as_ref()
                        || self.root.as_ref().is_some_and(|r| p == config::project_path(r))
                });
                if saved_path_is_keymap {
                    self.reload_keymap(cx);
                }
                if is_config {
                    self.load_config(cx);
                    if self.message.as_deref().is_none_or(|m| !m.starts_with("Config error")) {
                        self.flash("Saved. Config reloaded", cx);
                    }
                }
            }
            Err(e) => self.flash(e, cx),
        }
        self.refresh_git(cx);
    }

    fn toggle_git(&mut self, _: &ToggleGit, window: &mut Window, cx: &mut Context<Self>) {
        self.set_git_visible(!self.show_git, window, cx);
    }

    /// Create (or refresh) the git view for the current folder.
    fn ensure_git_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<GitView>> {
        let root = self.root.clone()?;
        if let Some(v) = &self.git_view {
            v.update(cx, |v, cx| v.reload(cx));
            return Some(v.clone());
        }
        let (syntaxes, theme, widths) = (self.syntaxes.clone(), self.theme.clone(), (self.layout.git_locations_width, self.layout.git_commits_width));
        let v = cx.new(|cx| GitView::new(root, syntaxes, theme, widths, cx));
        cx.subscribe_in(&v, window, |ws, _, ev: &GitEvent, window, cx| match ev {
            GitEvent::Close => ws.set_git_visible(false, window, cx),
            GitEvent::Refreshed => {
                ws.refresh_git(cx);
                cx.notify();
            }
            GitEvent::LayoutChanged(locations, commits) => {
                ws.layout.git_locations_width = *locations;
                ws.layout.git_commits_width = *commits;
                ws.layout = ws.layout.clone().sanitized();
                ws.layout.save();
            }
            GitEvent::OpenFile(rel) => {
                let path = ws.root.clone().unwrap_or_default().join(rel);
                ws.set_git_visible(false, window, cx);
                ws.open_file(&path, window, cx);
            }
        })
        .detach();
        let identity = self.active_def().and_then(|d| d.identity());
        v.update(cx, |v, cx| v.set_identity(identity, cx));
        self.git_view = Some(v.clone());
        Some(v)
    }

    fn set_git_visible(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        if show {
            let Some(view) = self.ensure_git_view(window, cx) else {
                self.flash("Open a folder first (⌘O)", cx);
                return;
            };
            self.show_git = true;
            window.focus(&view.read(cx).focus_handle(cx));
        } else {
            self.show_git = false;
            if let Some(ed) = self.active_editor() {
                let handle = ed.read(cx).focus_handle(cx);
                window.focus(&handle);
            } else {
                window.focus(&self.focus_handle);
            }
        }
        cx.notify();
    }

    /// `MIDE_PERF_TYPING=<n>`: drive `n` keystrokes, then scrolling, then a jump to the
    /// end of the file in the active editor, and print latency statistics. Set
    /// `MIDE_PERF_EXIT=1` to quit afterwards. See `scripts/perf.sh`.
    fn spawn_perf_script(&mut self, n: usize, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let exec = cx.background_executor().clone();
            let wait = move |ms: u64| exec.timer(Duration::from_millis(ms));
            wait(1500).await; // let the first paint and syntax loading settle
            perf::set_quiet(true);
            let editor = |cx: &mut gpui::AsyncApp| this.update(cx, |ws, _| ws.active_editor().cloned()).ok().flatten();
            let Some(ed) = editor(cx) else {
                eprintln!("[perf-summary] no editor open: pass a file to mide");
                return;
            };

            perf::clear();
            for i in 0..n {
                let _ = ed.update(cx, |ed, cx| ed.perf_type(i, cx));
                wait(25).await;
            }
            perf::summary("typing");

            perf::clear();
            for _ in 0..200 {
                let _ = ed.update(cx, |ed, cx| ed.perf_scroll(3.0, cx));
                wait(16).await;
            }
            perf::summary("scrolling (3 lines per frame)");

            perf::clear();
            let _ = ed.update(cx, |ed, cx| {
                let last = ed.buffer.len_lines();
                ed.goto(last, 1, cx);
            });
            wait(400).await;
            perf::summary("jump to end of file");

            perf::write_json();
            if std::env::var_os("MIDE_PERF_EXIT").is_some() {
                let _ = cx.update(|cx| cx.quit());
            }
        })
        .detach();
    }

    /// Open file:// URLs / paths handed to us by macOS (Finder, `open -a`, Dock drops).
    pub fn open_urls(&mut self, urls: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        for url in urls {
            if let Some(path) = url_to_path(&url) {
                self.open_path(&path, window, cx);
            }
        }
    }

    /// A folder becomes the project; a file opens in the current project, or
    /// brings its folder along when nothing is open yet.
    pub fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if path.is_dir() {
            self.open_folder(path.to_owned(), window, cx);
        } else if path.is_file() {
            if self.root.is_none() {
                if let Some(dir) = path.parent() {
                    self.open_folder(dir.to_owned(), window, cx);
                }
            }
            self.open_file(path, window, cx);
        }
        cx.activate(true);
    }

    // ---- config ------------------------------------------------------------------------

    fn load_config(&mut self, cx: &mut Context<Self>) {
        let trusted = self.root.as_deref().is_some_and(trust::is_trusted);
        let loaded = config::load(self.root.as_deref(), self.probed_tools, trusted);
        self.config = loaded.config;
        if let Some(e) = loaded.errors.first() {
            self.flash(format!("Config error (using defaults for that file): {e}"), cx);
        }
        self.apply_fonts(cx);
        if self.active_profile.is_some() || !self.config.env_profiles.is_empty() {
            let keep = self.active_profile.clone();
            self.apply_profile(keep, false, true, cx);
        }
        if loaded.blocked_commands {
            self.flash(
                "This folder's .mide/config.toml defines terminal commands. They are NOT run until you \
                 trust the folder: command palette ▸ “Workspace: Trust This Folder”",
                cx,
            );
        }
    }

    /// Allow this folder's own `.mide/config.toml` to define terminal commands.
    fn trust_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        if let Err(e) = trust::trust(&root) {
            self.flash(format!("Could not save trust: {e}"), cx);
            return;
        }
        self.load_config(cx);
        if self.terminals.is_empty() {
            for name in self.config.open_terminals.clone() {
                self.spawn_terminal(&name, window, cx);
            }
        }
        self.flash("Folder trusted: its terminal profiles and sessions are enabled", cx);
    }

    /// Resolve the configured fonts against what is installed and apply them.
    fn apply_fonts(&mut self, cx: &mut Context<Self>) {
        // Probe one family at a time instead of listing every installed font (~70 ms):
        // a family that is missing resolves to the same fallback as a nonsense name.
        let ts = cx.text_system().clone();
        let font = |name: &str| gpui::Font {
            family: name.to_owned().into(),
            features: gpui::FontFeatures::default(),
            fallbacks: None,
            weight: gpui::FontWeight::NORMAL,
            style: gpui::FontStyle::Normal,
        };
        let nothing = ts.resolve_font(&font("\u{1}no-such-font"));
        let exists = |name: &str| ts.resolve_font(&font(name)) != nothing;

        let editor = fonts::resolve_with(&self.config.editor_font_family, exists);
        let term = fonts::resolve_with(self.config.terminal_family(), exists);
        let missing = editor != self.config.editor_font_family;
        let wanted = self.config.editor_font_family.clone();
        let new = Fonts {
            editor_family: editor.clone().into(),
            editor_size: fonts::zoomed(self.config.editor_font_size, self.layout.font_zoom),
            term_family: term.into(),
            term_size: fonts::zoomed(self.config.terminal_size(), self.layout.font_zoom),
        };
        let changed = fonts::get() != new;
        fonts::set(new);
        if missing {
            self.flash(format!("Font “{wanted}” is not installed; using {editor}"), cx);
        }
        if changed {
            cx.refresh_windows();
        }
    }

    /// ⌘+ / ⌘- (`Some(±1)`) and ⌘0 (`None`): change the text size everywhere, and remember it.
    fn zoom(&mut self, step: Option<f32>, cx: &mut Context<Self>) {
        let old_line = fonts::line_height();
        self.layout.font_zoom = step.map_or(0.0, |s| fonts::step_zoom(self.config.editor_font_size, self.layout.font_zoom, s));
        self.layout.save();
        self.apply_fonts(cx);
        let ratio = fonts::line_height() / old_line;
        for editor in self.tabs.clone() {
            editor.update(cx, |ed, cx| ed.rescale(ratio, cx));
        }
        self.flash(format!("Font size {} pt", fonts::editor_size()), cx);
    }

    fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        self.layout.soft_wrap = !self.layout.soft_wrap;
        self.layout.save();
        let wrap = self.layout.soft_wrap;
        for editor in self.tabs.clone() {
            editor.update(cx, |ed, cx| ed.set_wrap(wrap, cx));
        }
        let long = self.active_editor().is_some_and(|e| e.read(cx).buffer.len_lines() > crate::display::MAX_WRAP_LINES);
        let note = if wrap && long { " (not applied to this file: it has too many lines)" } else { "" };
        self.flash(format!("Soft wrap {}{note}", if wrap { "on" } else { "off" }), cx);
    }

    fn toggle_minimap(&mut self, cx: &mut Context<Self>) {
        self.layout.minimap = !self.layout.minimap;
        self.layout.save();
        let on = self.layout.minimap;
        for editor in self.tabs.clone() {
            editor.update(cx, |ed, cx| ed.set_minimap(on, cx));
        }
    }

    /// Open `~/.config/mide/keymap.toml`, creating it from the template first.
    fn edit_keymap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = crate::keymap::path() else { return };
        if !path.exists() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(&path, crate::keymap::TEMPLATE) {
                return self.flash(format!("Cannot create {}: {e}", path.display()), cx);
            }
        }
        self.open_file(&path, window, cx);
    }

    /// Re-read the key bindings from disk without restarting.
    fn reload_keymap(&mut self, cx: &mut Context<Self>) {
        cx.clear_key_bindings();
        crate::bind_keys(cx);
        crate::keymap::apply_user_keymap(cx);
        crate::set_menus(cx);
        match crate::keymap::take_errors().into_iter().next() {
            Some(e) => self.flash(e, cx),
            None => self.flash("Keymap reloaded", cx),
        }
    }

    fn edit_config(&mut self, project: bool, window: &mut Window, cx: &mut Context<Self>) {
        let path = if project {
            let Some(root) = &self.root else {
                self.flash("Open a folder first (⌘O)", cx);
                return;
            };
            config::project_path(root)
        } else {
            let Some(p) = config::global_path() else { return };
            p
        };
        if !path.exists() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(&path, config::TEMPLATE) {
                self.flash(format!("Cannot create {}: {e}", path.display()), cx);
                return;
            }
        }
        self.open_file(&path, window, cx);
    }

    // ---- terminals ---------------------------------------------------------------------

    fn terminal_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.show_term
            && self.terminals.get(self.active_term).is_some_and(|s| s.view.read(cx).focus_handle(cx).is_focused(window))
    }

    fn spawn_terminal(&mut self, profile_name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.flash("Open a folder first (⌘O)", cx);
            return;
        };
        let profile = self.config.profile(profile_name).cloned().unwrap_or_else(|| config::Profile {
            name: profile_name.to_owned(),
            ..Default::default()
        });
        let mut opts = config::spawn_options(&profile, &root, self.config.scrollback);
        opts.env.extend(self.profile_spawn_env());
        let view = match TerminalView::spawn(opts, cx) {
            Ok(v) => v,
            Err(e) => {
                self.flash(format!("Cannot start '{profile_name}': {e}"), cx);
                return;
            }
        };
        // "Claude", "Claude 2", "Claude 3", ...
        let taken = self.terminals.iter().filter(|s| s.name == profile.name || s.name.starts_with(&format!("{} ", profile.name))).count();
        let name = if taken == 0 { profile.name.clone() } else { format!("{} {}", profile.name, taken + 1) };

        cx.subscribe_in(&view, window, |ws, view, ev: &TerminalEvent, window, cx| match ev {
            TerminalEvent::TitleChanged => cx.notify(),
            TerminalEvent::OpenLink(link) => ws.open_link(link.clone(), window, cx),
            TerminalEvent::Exited(code) => {
                let Some(ix) = ws.terminals.iter().position(|s| &s.view == view) else { return };
                if code.is_none_or(|c| c == 0) {
                    ws.close_session(ix, true, window, cx);
                } else {
                    let name = ws.terminals[ix].name.clone();
                    ws.flash(format!("'{name}' exited with code {}. ⌘W closes the tab", code.unwrap_or(-1)), cx);
                }
            }
        })
        .detach();
        let handle = view.read(cx).focus_handle(cx);
        self.terminals.push(Session {
            name,
            spawned_from: profile.name.clone(),
            plain: profile.command.is_none(),
            stale: false,
            view,
        });
        self.active_term = self.terminals.len() - 1;
        self.show_term = true;
        self.show_git = false;
        window.focus(&handle);
        cx.notify();
    }

    /// Close a session. A still-running one needs a second request unless `force`.
    fn close_session(&mut self, ix: usize, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.terminals.get(ix) else { return };
        let id = session.view.entity_id();
        let running = session.view.read(cx).exited.is_none();
        if running && !force && self.pending_term_close != Some(id) {
            self.pending_term_close = Some(id);
            let name = session.name.clone();
            self.flash(format!("'{name}' is still running: press ⌘W (or click ×) again to end it"), cx);
            return;
        }
        self.pending_term_close = None;
        self.terminals.remove(ix); // dropping the view ends the process
        self.active_term = self.active_term.min(self.terminals.len().saturating_sub(1));
        if self.terminals.is_empty() {
            self.show_term = false;
            self.focus_main(window, cx);
        } else {
            let h = self.terminals[self.active_term].view.read(cx).focus_handle(cx);
            window.focus(&h);
        }
        cx.notify();
    }

    /// ⌘-click in a terminal: URLs go to the browser, file references open in the editor.
    fn open_link(&mut self, link: crate::links::Link, window: &mut Window, cx: &mut Context<Self>) {
        match link {
            crate::links::Link::Url(url) => cx.open_url(&url),
            crate::links::Link::File { path, line, column } => {
                let expanded = match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
                    (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
                    _ => PathBuf::from(&path),
                };
                let full = if expanded.is_absolute() { expanded } else { self.root.clone().unwrap_or_default().join(expanded) };
                if !full.is_file() {
                    return self.flash(format!("No file “{path}” here"), cx);
                }
                self.show_term = true;
                self.open_file(&full, window, cx);
                if let (Some(line), Some(ed)) = (line, self.active_editor().cloned()) {
                    ed.update(cx, |ed, cx| ed.goto(line, column.unwrap_or(1), cx));
                }
            }
        }
    }

    /// Open a second shell beside the active session; again to go back to one.
    fn split_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.terminals.get(self.active_term).map(|s| s.view.entity_id());
        if self.term_split.is_some_and(|(a, b)| active == Some(a) || active == Some(b)) {
            self.term_split = None;
            return cx.notify();
        }
        let Some(first) = active else { return self.spawn_terminal("Shell", window, cx) };
        let before = self.terminals.len();
        self.spawn_terminal("Shell", window, cx);
        if self.terminals.len() > before {
            self.term_split = Some((first, self.terminals[self.active_term].view.entity_id()));
        }
    }

    /// The sessions the panel shows: the active one, or both halves of a split it belongs to.
    fn visible_terminals(&self) -> Vec<usize> {
        let active = self.active_term.min(self.terminals.len().saturating_sub(1));
        let find = |id| self.terminals.iter().position(|s| s.view.entity_id() == id);
        if let Some((a, b)) = self.term_split {
            if let (Some(a), Some(b)) = (find(a), find(b)) {
                if a == active || b == active {
                    return vec![a, b];
                }
            }
        }
        vec![active]
    }

    fn focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_editor() {
            Some(ed) => {
                let h = ed.read(cx).focus_handle(cx);
                window.focus(&h);
            }
            None => window.focus(&self.focus_handle),
        }
    }

    fn toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() && self.terminals.is_empty() {
            self.flash("Open a folder first (⌘O)", cx);
            return;
        }
        if self.show_term {
            self.show_term = false;
            self.focus_main(window, cx);
        } else if self.terminals.is_empty() {
            self.spawn_terminal("Shell", window, cx);
        } else {
            self.show_term = true;
            self.show_git = false;
            let h = self.terminals[self.active_term].view.read(cx).focus_handle(cx);
            window.focus(&h);
        }
        cx.notify();
    }

    fn new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        match self.config.profiles.as_slice() {
            [only] => {
                let name = only.name.clone();
                self.spawn_terminal(&name, window, cx)
            }
            _ => self.open_palette(PaletteKind::Profiles, window, cx),
        }
    }

    // ---- panels: resize, dock, drag & drop -----------------------------------------------

    fn begin_resize(&mut self, target: ResizeTarget, e: &MouseDownEvent) {
        let (start, size) = match target {
            ResizeTarget::Sidebar => (f32::from(e.position.x), self.layout.sidebar_width),
            ResizeTarget::TerminalBottom => (f32::from(e.position.y), self.layout.terminal_height),
            ResizeTarget::TerminalLeft | ResizeTarget::TerminalRight => {
                (f32::from(e.position.x), self.layout.terminal_width)
            }
        };
        self.resizing = Some(ResizeDrag { target, start, size });
    }

    fn on_root_mouse_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.resizing else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            // The button was released somewhere we didn't see (e.g. outside the window).
            self.end_resize(cx);
            return;
        }
        let win = window.bounds().size;
        let (x, y) = (f32::from(e.position.x), f32::from(e.position.y));
        match d.target {
            ResizeTarget::Sidebar => {
                self.layout.sidebar_width = d.size + x - d.start;
            }
            ResizeTarget::TerminalBottom => {
                // Dragging the handle up makes the panel taller.
                let max = (f32::from(win.height) - 140.0).max(layout::TERMINAL_HEIGHT_RANGE.0);
                self.layout.terminal_height = (d.size - (y - d.start)).min(max);
            }
            ResizeTarget::TerminalLeft => {
                let max = (f32::from(win.width) - 360.0).max(layout::TERMINAL_WIDTH_RANGE.0);
                self.layout.terminal_width = (d.size + x - d.start).min(max);
            }
            ResizeTarget::TerminalRight => {
                let max = (f32::from(win.width) - 360.0).max(layout::TERMINAL_WIDTH_RANGE.0);
                self.layout.terminal_width = (d.size - (x - d.start)).min(max);
            }
        }
        self.layout = self.layout.clone().sanitized();
        cx.notify();
    }

    fn end_resize(&mut self, cx: &mut Context<Self>) {
        if self.resizing.take().is_some() {
            self.layout.save();
            cx.notify();
        }
    }

    fn on_root_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.end_resize(cx);
    }

    fn resize_handle(&self, id: &'static str, target: ResizeTarget, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let bar = target == ResizeTarget::TerminalBottom;
        let dark = target != ResizeTarget::Sidebar;
        div()
            .id(id)
            .flex_none()
            .when(bar, |d| d.h(px(5.)).w_full().cursor(CursorStyle::ResizeUpDown))
            .when(!bar, |d| d.w(px(5.)).h_full().cursor(CursorStyle::ResizeLeftRight))
            .bg(rgb(if dark { ui().pane_border } else { ui().handle }))
            .hover(|h| h.bg(rgb(ui().accent)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, _| this.begin_resize(target, e)),
            )
    }

    fn dock_terminal(&mut self, dock: Dock, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.terminal_dock = dock;
        self.layout.save();
        if let Some(s) = self.terminals.get(self.active_term) {
            let h = s.view.read(cx).focus_handle(cx);
            window.focus(&h);
        }
        self.flash(format!("Terminal docked {}", dock.label()), cx);
    }

    /// Switch the app (and terminal) theme. The editor's own theme is unaffected.
    fn set_theme(&mut self, mode: theme::Mode, cx: &mut Context<Self>) {
        theme::set(mode);
        self.layout.theme = mode;
        self.layout.save();
        cx.refresh_windows();
        self.flash(format!("{} theme", mode.label()), cx);
    }

    fn toggle_theme(&mut self, _: &ToggleTheme, _: &mut Window, cx: &mut Context<Self>) {
        self.set_theme(theme::mode().toggled(), cx);
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.layout.show_sidebar = !self.layout.show_sidebar;
        self.layout.save();
        cx.notify();
    }

    /// Translucent targets that appear over the window while a panel is dragged.
    fn render_drop_zones(&self, cx: &mut Context<Self>) -> gpui::Div {
        let zone = |id: &'static str, label: &'static str, dock: Dock, cx: &mut Context<Self>| {
            div()
                .id(id)
                .absolute()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.))
                .text_color(rgb(ui().on_accent))
                .bg(rgba((ui().accent << 8) | 0x38))
                .border_2()
                .border_color(rgba((ui().accent << 8) | 0x99))
                .rounded(px(6.))
                .drag_over::<DraggedPanel>(|s, _, _, _| s.bg(rgba((ui().accent << 8) | 0xa0)).border_color(rgb(ui().accent)))
                .on_drop(cx.listener(move |this, _: &DraggedPanel, window, cx| this.dock_terminal(dock, window, cx)))
                .child(label)
        };
        // Leave the status bar (22px) uncovered.
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom(px(22.))
            .child(zone("zone-left", "Dock left", Dock::Left, cx).top(px(6.)).bottom(px(6.)).left(px(6.)).w_1_4())
            .child(zone("zone-right", "Dock right", Dock::Right, cx).top(px(6.)).bottom(px(6.)).right(px(6.)).w_1_4())
            .child(zone("zone-bottom", "Dock bottom", Dock::Bottom, cx).left_1_4().right_1_4().bottom(px(6.)).h_1_3())
    }

    // ---- palette -----------------------------------------------------------------------

    fn open_palette(&mut self, kind: PaletteKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(true);
            self.refocus_after_palette(window, cx);
            return;
        }
        // A new prompt abandons any rename that was waiting for a name.
        self.pending_rename = None;
        let name_prompt = match &kind {
            PaletteKind::Name { placeholder, initial } => Some((placeholder.clone(), initial.clone())),
            _ => None,
        };
        let goto = matches!(kind, PaletteKind::GotoLine);
        let (items, text_kind, placeholder) = match kind {
            PaletteKind::Name { .. } => (Vec::new(), Kind::Text, ""),
            PaletteKind::EnvProfiles => {
                let home = Self::home_dir();
                let mut items: Vec<Item> = self
                    .config
                    .env_profiles
                    .iter()
                    .map(|p| Item {
                        label: format!(
                            "{}{}{}",
                            if self.active_profile.as_deref() == Some(p.name.as_str()) { "● " } else { "" },
                            p.name,
                            p.identity().map(|i| format!(" — {i}")).unwrap_or_default()
                        ),
                        shortcut: p.kubeconfig.as_ref().map(|k| profile::expand(k, &home).rsplit('/').next().unwrap_or("").to_owned()).unwrap_or_default(),
                        choice: Choice::EnvProfile(p.name.clone()),
                    })
                    .collect();
                items.push(Item { label: "No profile".into(), shortcut: String::new(), choice: Choice::EnvProfile(String::new()) });
                (items, Kind::Text, "Switch profile…")
            }
            PaletteKind::GotoLine => (Vec::new(), Kind::Text, "Go to line (e.g. 120 or 120:8)"),
            PaletteKind::ConfirmSwitch { dirty, name } => {
                let items = vec![
                    Item {
                        label: format!("Discard unsaved changes in {dirty} file{} and open {name}", plural(dirty)),
                        shortcut: "↵".into(),
                        choice: Choice::Index(0),
                    },
                    Item { label: "Cancel".into(), shortcut: "esc".into(), choice: Choice::Index(1) },
                ];
                (items, Kind::Text, "You have unsaved changes")
            }
            PaletteKind::Files => {
                let Some(root) = self.root.clone() else {
                    self.flash("Open a folder first (⌘O)", cx);
                    return;
                };
                let items = mide_files::list_files(&root, MAX_QUICK_OPEN_FILES)
                    .into_iter()
                    .map(|rel| Item { shortcut: String::new(), choice: Choice::File(root.join(&rel)), label: rel })
                    .collect();
                (items, Kind::Path, "Go to file…")
            }
            PaletteKind::Commands => (self.command_items(), Kind::Text, "Type a command…"),
            PaletteKind::Places { items, placeholder } => (items, Kind::Text, placeholder),
            PaletteKind::Profiles => {
                let items = self
                    .config
                    .profiles
                    .iter()
                    .map(|p| Item {
                        label: match &p.command {
                            Some(c) => format!("{} — {c}", p.name),
                            None => p.name.clone(),
                        },
                        shortcut: String::new(),
                        choice: Choice::Terminal(p.name.clone()),
                    })
                    .collect();
                (items, Kind::Text, "New terminal session…")
            }
        };
        let palette = if let Some((ph, init)) = name_prompt {
            cx.new(|cx| Palette::input_with(&ph, &init, cx))
        } else if goto {
            cx.new(|cx| Palette::input(placeholder, cx))
        } else {
            cx.new(|cx| Palette::new(items, text_kind, placeholder, cx))
        };
        cx.subscribe_in(&palette, window, |ws, _, ev: &PaletteEvent, window, cx| match ev {
            PaletteEvent::Dismissed => {
                ws.pending_open = None;
                ws.pending_name = None;
                ws.pending_rename = None;
                ws.close_palette(true);
                ws.refocus_after_palette(window, cx);
                cx.notify();
            }
            PaletteEvent::Chosen(choice) => {
                ws.close_palette(false);
                // Give the keyboard back first; a command that moves focus then overrides this.
                ws.refocus_after_palette(window, cx);
                ws.run_choice(choice.clone(), window, cx);
                cx.notify();
            }
        })
        .detach();
        self.palette_prev_focus = window.focused(cx);
        window.focus(&palette.read(cx).focus_handle(cx));
        self.palette = Some(palette);
        cx.notify();
    }

    fn close_palette(&mut self, _restore: bool) {
        self.palette = None;
        self.search = None;
    }

    /// ⇧⌘F: search every file in the project.
    fn find_in_files(&mut self, _: &FindInFiles, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return self.flash("Open a folder first (⌘O)", cx);
        };
        if self.search.is_some() {
            self.close_palette(true);
            self.refocus_after_palette(window, cx);
            return cx.notify();
        }
        self.close_palette(false);
        let seed = self
            .active_editor()
            .map(|e| e.read(cx).buffer.selected_text())
            .filter(|s| !s.is_empty() && !s.contains('\n'))
            .unwrap_or_default();
        let view = cx.new(|cx| SearchView::new(root, &seed, cx));
        cx.subscribe_in(&view, window, |ws, _, ev: &SearchEvent, window, cx| match ev {
            SearchEvent::Dismissed => {
                ws.close_palette(true);
                ws.refocus_after_palette(window, cx);
                cx.notify();
            }
            SearchEvent::Open { path, line, col } => {
                let (path, line, col) = (path.clone(), *line, *col);
                ws.close_palette(false);
                ws.open_file(&path, window, cx);
                if let Some(ed) = ws.active_editor().cloned() {
                    ed.update(cx, |ed, cx| ed.goto(line + 1, col + 1, cx));
                }
                cx.notify();
            }
        })
        .detach();
        self.palette_prev_focus = window.focused(cx);
        window.focus(&view.read(cx).focus_handle(cx));
        self.search = Some(view);
        cx.notify();
    }

    fn refocus_after_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.palette_prev_focus.take() {
            Some(h) => window.focus(&h),
            None => self.focus_main(window, cx),
        }
    }

    fn command_items(&self) -> Vec<Item> {
        let cmd = |label: &str, shortcut: &str, c: Command| Item {
            label: label.to_owned(),
            shortcut: shortcut.to_owned(),
            choice: Choice::Command(c),
        };
        let mut items = vec![
            cmd("File: Open Folder…", "⌘O", Command::OpenFolder),
            cmd("File: Close Folder", "", Command::CloseFolder),
            cmd("File: Go to File…", "⌘P", Command::QuickOpen),
            cmd("Edit: Go to Line…", "⌃G", Command::GotoLine),
            cmd("File: New File", "⌘N", Command::NewFile),
            cmd("File: Save", "⌘S", Command::Save),
            cmd("Find: In Files…", "⇧⌘F", Command::FindInFiles),
            cmd("File: New Window", "⇧⌘N", Command::NewWindow),
            cmd("File: Open Folder in New Window…", "⌥⌘O", Command::OpenFolderInNewWindow),
            cmd("Git: Stage Hunk", "", Command::StageHunk),
            cmd("Git: Stage Selected Lines", "", Command::StageLines),
            cmd("Git: Search History…", "", Command::SearchHistory),
            cmd("Git: Rename Current Branch…", "", Command::RenameBranch),
            cmd("Git: Delete Branch…", "", Command::DeleteBranch),
            cmd("Git: Force Delete Branch…", "", Command::ForceDeleteBranch),
            cmd("Git: Rebase Current Branch onto…", "", Command::Rebase),
            cmd("Git: Continue Rebase", "", Command::RebaseContinue),
            cmd("Git: Skip Commit in Rebase", "", Command::RebaseSkip),
            cmd("Git: Abort Rebase or Merge", "", Command::AbortRebaseOrMerge),
            cmd("Git: Show Conflicted Files", "", Command::ConflictedFiles),
            cmd("Conflict: Next", "", Command::NextConflict),
            cmd("Conflict: Accept Current Change", "", Command::KeepCurrent),
            cmd("Conflict: Accept Incoming Change", "", Command::KeepIncoming),
            cmd("Conflict: Accept Both Changes", "", Command::KeepBoth),
            cmd("Terminal: Send Working Diff", "", Command::SendDiff),
            cmd("Terminal: Split / Unsplit", "⌘\\", Command::SplitTerminal),
            cmd("Git: Revert Hunk", "", Command::RevertHunk),
            cmd("Language: Go to Definition", "F12", Command::GoToDefinition),
            cmd("Language: Go to Symbol in File…", "⌘R", Command::GoToSymbol),
            cmd("Language: Find References", "⇧F12", Command::FindReferences),
            cmd("Language: Rename Symbol…", "F2", Command::RenameSymbol),
            cmd("Language: Show All Problems", "⇧⌘M", Command::ShowProblems),
            cmd("Language: Next Problem", "F8", Command::NextProblem),
            cmd("Language: Previous Problem", "⇧F8", Command::PrevProblem),
            cmd("Git: Next Change", "⌥⌘↓", Command::NextChange),
            cmd("Git: Previous Change", "⌥⌘↑", Command::PrevChange),
            cmd("Terminal: Send Selection", "", Command::SendSelection),
            cmd("Terminal: Send File Path", "", Command::SendPath),
            cmd("File: Save As…", "⇧⌘S", Command::SaveAs),
            cmd("File: Reload from Disk", "", Command::ReloadFromDisk),
            cmd("File: Close Tab", "⌘W", Command::CloseTab),
            cmd("View: Next Tab", "⌃Tab", Command::NextTab),
            cmd("View: Previous Tab", "⌃⇧Tab", Command::PrevTab),
            cmd("Git: Show History", "⌃⇧G", Command::ToggleGit),
            cmd("Terminal: Toggle Panel", "⌃`", Command::ToggleTerminal),
            cmd("Terminal: New Session…", "⌘⇧T", Command::NewTerminal),
            cmd("Terminal: Close Session", "⌘W", Command::CloseTerminal),
            cmd("Terminal: Dock Bottom", "", Command::DockBottom),
            cmd("Terminal: Dock Left", "", Command::DockLeft),
            cmd("Terminal: Dock Right", "", Command::DockRight),
            cmd("View: Toggle Sidebar", "⌘B", Command::ToggleSidebar),
            cmd("View: Light Theme", "", Command::ThemeLight),
            cmd("View: Dark Theme", "", Command::ThemeDark),
            cmd("View: Toggle Light/Dark Theme", "⌘⌥T", Command::ToggleTheme),
            cmd("View: Toggle Soft Wrap", "⌥Z", Command::ToggleWrap),
            cmd("View: Toggle Minimap", "", Command::ToggleMinimap),
            cmd("View: Split Editor / Unsplit", "⌥⌘\\", Command::SplitEditor),
            cmd("View: Fold / Unfold Block", "⌥⌘[", Command::ToggleFold),
            cmd("View: Unfold All", "⌥⌘]", Command::UnfoldAll),
            cmd("View: Zoom In", "⌘+", Command::ZoomIn),
            cmd("View: Zoom Out", "⌘-", Command::ZoomOut),
            cmd("View: Reset Zoom", "⌘0", Command::ZoomReset),
        ];
        for p in &self.config.profiles {
            items.push(Item {
                label: format!("Terminal: New {} Session", p.name),
                shortcut: String::new(),
                choice: Choice::Terminal(p.name.clone()),
            });
        }
        items.extend([
            cmd("Workspace: Trust This Folder", "", Command::TrustFolder),
            cmd("Preferences: Edit Global Config", "", Command::EditGlobalConfig),
            cmd("Preferences: Edit Project Config", "", Command::EditProjectConfig),
            cmd("Profile: Switch…", "", Command::SwitchProfile),
            cmd("Profile: Restart Stale Terminals", "", Command::RestartStale),
            cmd("Profile: Edit Profiles", "", Command::EditGlobalConfig),
            cmd("Preferences: Edit Keybindings", "", Command::EditKeymap),
            cmd("Preferences: Reload Keymap", "", Command::ReloadKeymap),
            cmd("Preferences: Reload Config", "", Command::ReloadConfig),
            cmd("Quit", "⌘Q", Command::Quit),
        ]);
        items
    }

    fn run_choice(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        match choice {
            Choice::File(path) => self.open_file(&path, window, cx),
            Choice::Location(path, at) => self.go_to_place(&path, at, window, cx),
            Choice::Branch(name) => {
                self.picked_branch(name, cx);
                self.focus_main(window, cx);
            }
            Choice::Commit(hash) => self.open_commit(hash, window, cx),
            Choice::Text(name) if self.pending_rename.is_some() => {
                if let Some((editor, at)) = self.pending_rename.take() {
                    self.rename_to(editor, at, name, window, cx);
                }
                self.focus_main(window, cx);
            }
            Choice::Terminal(name) => self.spawn_terminal(&name, window, cx),
            Choice::EnvProfile(name) => self.apply_profile((!name.is_empty()).then_some(name), true, false, cx),
            // Only used by prompts that own their palette (the git window).
            Choice::Index(0) => {
                if let Some(path) = self.pending_open.take() {
                    self.switch_folder(path, true, window, cx);
                }
            }
            Choice::Text(text) if self.pending_name.is_some() => {
                if let Some(action) = self.pending_name.take() {
                    self.apply_name(action, text, window, cx);
                }
            }
            Choice::Text(text) => match parse_goto(&text) {
                Some((line, col)) => {
                    if let Some(ed) = self.active_editor().cloned() {
                        ed.update(cx, |ed, cx| ed.goto(line, col, cx));
                    }
                    self.focus_main(window, cx);
                }
                None => self.flash(format!("“{text}” is not a line number"), cx),
            },
            Choice::Index(_) => self.pending_open = None,
            Choice::Command(c) => match c {
                Command::OpenFolder => self.prompt_open_folder(&OpenFolder, window, cx),
                Command::CloseFolder => self.close_folder(&CloseFolder, window, cx),
                Command::QuickOpen => self.open_palette(PaletteKind::Files, window, cx),
                Command::GotoLine if self.active_editor().is_some() => self.open_palette(PaletteKind::GotoLine, window, cx),
                Command::GotoLine => {}
                Command::FindInFiles => self.find_in_files(&FindInFiles, window, cx),
                Command::StageHunk => self.stage_hunk(cx),
                Command::RevertHunk => self.revert_hunk(cx),
                Command::GoToDefinition => self.go_to_definition(window, cx),
                Command::StageLines => self.stage_lines(cx),
                Command::SearchHistory => self.search_history(window, cx),
                Command::RenameBranch => self.rename_branch(window, cx),
                Command::DeleteBranch => self.pick_branch(BranchPick::Delete, window, cx),
                Command::ForceDeleteBranch => self.pick_branch(BranchPick::ForceDelete, window, cx),
                Command::Rebase => self.pick_branch(BranchPick::Rebase, window, cx),
                Command::RebaseContinue => self.git_run("Continue rebase", mide_git::ops::rebase_continue, cx),
                Command::RebaseSkip => self.git_run("Skip commit", mide_git::ops::rebase_skip, cx),
                Command::AbortRebaseOrMerge => self.abort_rebase_or_merge(cx),
                Command::ConflictedFiles => self.show_conflicts(window, cx),
                Command::NextConflict => self.next_conflict(cx),
                Command::KeepCurrent => self.keep_conflict_side(mide_core::conflict::Keep::Current, cx),
                Command::KeepIncoming => self.keep_conflict_side(mide_core::conflict::Keep::Incoming, cx),
                Command::KeepBoth => self.keep_conflict_side(mide_core::conflict::Keep::Both, cx),
                Command::SendDiff => self.send_diff(window, cx),
                Command::SplitTerminal => self.split_terminal(window, cx),
                Command::GoToSymbol => self.go_to_symbol(window, cx),
                Command::FindReferences => self.find_references(window, cx),
                Command::RenameSymbol => self.rename_symbol(window, cx),
                Command::ShowProblems => self.show_problems(window, cx),
                Command::NextProblem => self.goto_problem(true, cx),
                Command::PrevProblem => self.goto_problem(false, cx),
                Command::NextChange | Command::PrevChange => {
                    let fwd = c == Command::NextChange;
                    if let Some(ed) = self.active_editor().cloned() {
                        ed.update(cx, |ed, cx| ed.goto_change(fwd, cx));
                    }
                }
                Command::SwitchProfile => self.open_profile_picker(window, cx),
                Command::RestartStale => self.restart_stale(window, cx),
                Command::EditKeymap => self.edit_keymap(window, cx),
                Command::ReloadKeymap => self.reload_keymap(cx),
                Command::NewWindow => {
                    crate::open_main_window(cx, None, None);
                }
                Command::OpenFolderInNewWindow => self.open_folder_in_new_window(&OpenFolderInNewWindow, window, cx),
                Command::SendSelection => self.send_selection(window, cx),
                Command::SendPath => {
                    if let Some(p) = self.active_editor().and_then(|e| e.read(cx).path.clone()) {
                        let rel = self.relative_to_root(&p);
                        self.send_to_terminal(rel, true, window, cx);
                    }
                }
                Command::NewFile => self.new_file(&NewFile, window, cx),
                Command::Save => self.save(&Save, window, cx),
                Command::SaveAs => self.save_as(&SaveAs, window, cx),
                Command::ReloadFromDisk => {
                    if let Some(ed) = self.active_editor().cloned() {
                        match ed.update(cx, |ed, cx| ed.reload_from_disk(cx)) {
                            Ok(()) => self.flash("Reloaded from disk", cx),
                            Err(e) => self.flash(e, cx),
                        }
                    }
                }
                Command::CloseTab => self.close_tab(self.active, window, cx),
                Command::NextTab => self.next_tab(&NextTab, window, cx),
                Command::PrevTab => self.prev_tab(&PrevTab, window, cx),
                Command::ToggleGit => self.set_git_visible(!self.show_git, window, cx),
                Command::ToggleTerminal => self.toggle_terminal(&ToggleTerminal, window, cx),
                Command::NewTerminal => self.new_terminal(&NewTerminal, window, cx),
                Command::CloseTerminal => self.close_session(self.active_term, false, window, cx),
                Command::DockBottom => self.dock_terminal(Dock::Bottom, window, cx),
                Command::DockLeft => self.dock_terminal(Dock::Left, window, cx),
                Command::DockRight => self.dock_terminal(Dock::Right, window, cx),
                Command::ToggleSidebar => self.toggle_sidebar(&ToggleSidebar, window, cx),
                Command::ThemeLight => self.set_theme(theme::Mode::Light, cx),
                Command::ThemeDark => self.set_theme(theme::Mode::Dark, cx),
                Command::ToggleTheme => self.toggle_theme(&ToggleTheme, window, cx),
                Command::ToggleWrap => self.toggle_wrap(cx),
                Command::ToggleMinimap => self.toggle_minimap(cx),
                Command::SplitEditor => self.split_editor(window, cx),
                Command::ToggleFold => {
                    if let Some(ed) = self.active_editor().cloned() {
                        ed.update(cx, |ed, cx| ed.toggle_fold(cx));
                    }
                }
                Command::UnfoldAll => {
                    if let Some(ed) = self.active_editor().cloned() {
                        ed.update(cx, |ed, cx| ed.unfold_all(cx));
                    }
                }
                Command::ZoomIn => self.zoom(Some(1.0), cx),
                Command::ZoomOut => self.zoom(Some(-1.0), cx),
                Command::ZoomReset => self.zoom(None, cx),
                Command::TrustFolder => self.trust_folder(window, cx),
                Command::EditGlobalConfig => self.edit_config(false, window, cx),
                Command::EditProjectConfig => self.edit_config(true, window, cx),
                Command::ReloadConfig => {
                    self.load_config(cx);
                    if self.message.as_deref().is_none_or(|m| !m.starts_with("Config error")) {
                        self.flash("Config reloaded", cx);
                    }
                }
                Command::Quit => self.quit(&Quit, window, cx),
            },
        }
    }

    fn quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        let mut dirty = self.tabs.iter().filter(|t| t.read(cx).buffer.is_dirty()).count();
        // Other windows count too (this window is being updated, so reading it fails and is skipped).
        for h in cx.windows() {
            if let Some(other) = h.downcast::<Workspace>() {
                if let Ok(n) = other.read_with(cx, |ws, cx| ws.tabs.iter().filter(|t| t.read(cx).buffer.is_dirty()).count()) {
                    dirty += n;
                }
            }
        }
        if dirty > 0 && !self.pending_quit {
            self.pending_quit = true;
            self.flash(format!("{dirty} unsaved file(s): press ⌘Q again to quit and discard changes"), cx);
            return;
        }
        self.persist_session(cx);
        if dirty > 0 {
            self.discard_backups(cx);
        }
        cx.quit();
    }

    // ---- sidebar -----------------------------------------------------------------------

    fn click_row(&mut self, path: PathBuf, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        if is_dir {
            if let Some(Err(e)) = self.tree.as_mut().map(|t| t.toggle(&path)) {
                self.flash(format!("Cannot read {}: {e}", path.display()), cx);
            }
            cx.notify();
        } else {
            self.open_file(&path, window, cx);
        }
    }

    // ---- rendering -----------------------------------------------------------------------

    /// The visible tree rows, recomputed only when the tree changed.
    fn sidebar_rows(&self) -> Rc<Vec<mide_files::Row>> {
        let Some(t) = self.tree.as_ref() else { return Rc::new(Vec::new()) };
        let mut cache = self.rows_cache.borrow_mut();
        if cache.0 != t.version() {
            *cache = (t.version(), Rc::new(t.rows()));
        }
        cache.1.clone()
    }

    fn render_row(&self, i: usize, row: &mide_files::Row, active_path: Option<&Path>, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let selected = active_path == Some(row.path.as_path());
        let icon = if row.is_dir {
            if row.expanded { "icons/folder-open.svg" } else { "icons/folder.svg" }
        } else {
            file_icon(&row.name)
        };
        let arrow = if !row.is_dir {
            None
        } else if row.expanded {
            Some("icons/chevron-down.svg")
        } else {
            Some("icons/chevron-right.svg")
        };
        let icon_color = if row.ignored { ui().icon_dim } else { ui().icon };
        let (path, is_dir) = (row.path.clone(), row.is_dir);
        let ctx_path = row.path.clone();
        div()
            .id(("row", i))
            .h(px(ROW_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .pl(px(6. + row.depth as f32 * 11.))
            .pr(px(6.))
            .when(selected, |d| d.bg(rgb(ui().sidebar_selected)))
            .when(!selected, |d| d.hover(|h| h.bg(rgb(ui().sidebar_hover))))
            .when(row.ignored, |d| d.text_color(rgb(ui().sidebar_dim)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.click_row(path.clone(), is_dir, window, cx)
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.show_sidebar_menu(e.position, ctx_path.clone(), is_dir, i == 0, cx);
                }),
            )
            .child(div().w(px(12.)).h(px(12.)).flex_none().when_some(arrow, |d, a| {
                d.child(svg().path(a).size(px(12.)).text_color(rgb(ui().icon)))
            }))
            .child(div().w(px(4.)).flex_none())
            .child(svg().path(icon).size(px(16.)).flex_none().text_color(rgb(icon_color)))
            .child(div().w(px(5.)).flex_none())
            .child(div().overflow_hidden().whitespace_nowrap().child(row.name.clone()))
    }

    /// Thin scroll indicator for the sidebar list, from the list's own scroll state.
    fn sidebar_thumb(&self) -> Option<gpui::Div> {
        let st = self.sidebar_scroll.0.borrow();
        let view = f32::from(st.base_handle.bounds().size.height);
        let max = f32::from(st.base_handle.max_offset().height);
        if max <= 0.5 || view <= 0.0 {
            return None;
        }
        let off = (-f32::from(st.base_handle.offset().y)).clamp(0.0, max);
        let thumb = (view * view / (view + max)).max(24.0).min(view);
        let at = off / max * (view - thumb);
        Some(div().absolute().top(px(at)).right(px(2.)).w(px(5.)).h(px(thumb)).rounded(px(3.)).bg(rgba(0x80808066)))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.sidebar_rows();
        div()
            .w(px(self.layout.sidebar_width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(ui().sidebar_bg))
            .text_size(px(13.))
            .text_color(rgb(ui().sidebar_text))
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .px(px(13.))
                    .pt(px(10.))
                    .text_size(px(11.))
                    .text_color(rgb(ui().sidebar_header))
                    .child("FOLDERS"),
            )
            .child(
                div().flex_1().min_h_0().relative().child(
                    uniform_list(
                        "tree",
                        rows.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            let active = this.active_editor().and_then(|e| e.read(cx).path.clone());
                            let rows = this.sidebar_rows();
                            range
                                .filter_map(|i| rows.get(i).map(|r| this.render_row(i, r, active.as_deref(), cx)))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(self.sidebar_scroll.clone())
                    .size_full(),
                )
                .children(self.sidebar_thumb()),
            )
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs.iter().enumerate().map(|(i, t)| {
            let ed = t.read(cx);
            let active = i == self.active;
            let dirty = ed.buffer.is_dirty();
            let fg = if active { ui().tab_active_text } else { ui().tab_inactive_text };
            let title: SharedString = ed.title().into();
            let drag = DraggedTab { ix: i, title: title.clone() };
            div()
                .id(("tab", i))
                .group("tab")
                .h(px(23.))
                .flex_none()
                .max_w(px(220.))
                .pl(px(12.))
                .pr(px(6.))
                .flex()
                .items_center()
                .gap(px(6.))
                .when(active, |d| d.bg(rgb(ui().tab_active_bg)).italic())
                .text_color(rgb(fg))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.activate(i, window, cx)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| this.show_tab_menu(e.position, i, cx)),
                )
                .on_drag(drag, |d, _, _, cx| {
                    let title = d.title.clone();
                    cx.new(|_| DragGhost(title))
                })
                .drag_over::<DraggedTab>(|s, _, _, _| s.bg(rgb(ui().tab_close_hover_bg)))
                .on_drop(cx.listener(move |this, d: &DraggedTab, _, cx| this.move_tab(d.ix, i, cx)))
                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().child(title))
                .child(
                    // Close button: always on the active tab, on hover for the others.
                    // A dirty tab shows ● until hovered, like Sublime.
                    div()
                        .id(("tab-close", i))
                        .w(px(14.))
                        .h(px(14.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(3.))
                        .text_size(px(12.))
                        .when(!active && !dirty, |d| d.invisible().group_hover("tab", |g| g.visible()))
                        .hover(|h| h.bg(rgb(ui().tab_close_hover_bg)).text_color(rgb(ui().tab_close_hover_text)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(i, window, cx)
                        }))
                        .child(if dirty { "●" } else { "×" }),
                )
        });
        // Many tabs scroll sideways (and the active one is kept in view) instead of clipping.
        div().h(px(25.)).flex_none().bg(rgb(ui().tabbar_bg)).text_size(px(12.)).child(
            div()
                .id("tabs")
                .size_full()
                .flex()
                .items_end()
                .overflow_x_scroll()
                .track_scroll(&self.tabs_scroll)
                .children(tabs),
        )
    }

    fn render_terminal_pane(&self, cx: &mut Context<Self>) -> gpui::Div {
        let dock = self.layout.terminal_dock;
        let pane = div().flex_none().flex().flex_col().bg(rgb(ui().term_bg)).border_color(rgb(ui().pane_border));
        let pane = match dock {
            Dock::Bottom => pane.h(px(self.layout.terminal_height)).w_full().border_t_1(),
            Dock::Left => pane.w(px(self.layout.terminal_width)).h_full().border_r_1(),
            Dock::Right => pane.w(px(self.layout.terminal_width)).h_full().border_l_1(),
        };
        pane
            .child(
                div()
                    .id("term-strip")
                    .cursor(CursorStyle::OpenHand)
                    // Drag the header onto a highlighted edge to dock the panel there.
                    .on_drag(DraggedPanel, |_, _, _, cx| cx.new(|_| DragGhost("Terminal".into())))
                    .h(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .px(px(6.))
                    .bg(rgb(ui().strip_bg))
                    .text_size(px(11.))
                    .text_color(rgb(ui().strip_text))
                    .children(self.terminals.iter().enumerate().map(|(i, s)| {
                        let is_active = i == self.active_term;
                        let title = s.view.read(cx).title().to_owned();
                        let exited = s.view.read(cx).exited.is_some();
                        div()
                            .id(("term-tab", i))
                            .h(px(20.))
                            .pl(px(10.))
                            .pr(px(4.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(4.))
                            .when(is_active, |d| d.bg(rgb(ui().strip_active_bg)).text_color(rgb(ui().strip_active_text)))
                            .when(!is_active, |d| d.hover(|h| h.bg(rgb(ui().strip_hover))))
                            .when(exited, |d| d.italic())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.active_term = i;
                                let h = this.terminals[i].view.read(cx).focus_handle(cx);
                                window.focus(&h);
                                cx.notify();
                            }))
                            .child(if s.stale { format!("⚠ {}", s.name) } else { s.name.clone() })
                            .when(!title.is_empty() && is_active, |d| {
                                d.child(div().max_w(px(260.)).truncate().text_color(rgb(ui().strip_dim)).child(title))
                            })
                            .child(
                                div()
                                    .id(("term-close", i))
                                    .w(px(14.))
                                    .h(px(14.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.))
                                    .hover(|h| h.bg(rgb(ui().strip_close_hover)))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.close_session(i, false, window, cx)
                                    }))
                                    .child("×"),
                            )
                    }))
                    .child(
                        div()
                            .id("term-new")
                            .w(px(22.))
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .text_size(px(14.))
                            .hover(|h| h.bg(rgb(ui().strip_hover)))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.new_terminal(&NewTerminal, window, cx)
                            }))
                            .child("+"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("term-dock")
                            .h(px(20.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .text_size(px(10.5))
                            .hover(|h| h.bg(rgb(ui().strip_hover)))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                let next = this.layout.terminal_dock.next();
                                this.dock_terminal(next, window, cx)
                            }))
                            .child(format!("⇆ {}", dock.label())),
                    ),
            )
            .child(div().flex_1().min_h_0().min_w_0().flex().children(self.visible_terminals().into_iter().enumerate().map(|(n, i)| {
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .when(n > 0, |d| d.border_l_1().border_color(rgb(ui().pane_border)))
                    .child(self.terminals[i].view.clone())
            })))
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> gpui::Div {
        let button = div()
            .id("open-folder")
            .px(px(22.))
            .h(px(34.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .bg(rgb(ui().accent))
            .hover(|h| h.bg(rgb(ui().accent_hover)))
            .text_color(rgb(ui().on_accent))
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.prompt_open_folder(&OpenFolder, window, cx)
            }))
            .child("Open Folder…");

        let recents = self.recent.iter().enumerate().map(|(i, p)| {
            let path = p.clone();
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let parent = p.parent().map(|d| d.display().to_string()).unwrap_or_default();
            div()
                .id(("recent", i))
                .w_full()
                .h(px(32.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|h| h.bg(rgb(ui().welcome_hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_folder(path.clone(), window, cx)
                }))
                .child(svg().path("icons/folder.svg").size(px(16.)).flex_none().text_color(rgb(ui().welcome_icon)))
                .child(div().text_color(rgb(ui().welcome_title)).child(name))
                .child(div().truncate().text_size(px(11.)).text_color(rgb(ui().welcome_muted)).child(parent))
        });

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(20.))
            .bg(rgb(ui().welcome_bg))
            .text_color(rgb(ui().welcome_text))
            .child(div().text_size(px(30.)).font_weight(FontWeight::LIGHT).text_color(rgb(ui().welcome_title)).child("mide"))
            .child(button)
            .child(div().text_size(px(12.)).child("⌘O to open a folder · its git history is picked up automatically (⌘⇧G)"))
            .when(!self.recent.is_empty(), |d| {
                d.child(
                    div()
                        .w(px(460.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .text_size(px(13.))
                        .child(
                            div()
                                .px(px(10.))
                                .pb(px(4.))
                                .text_size(px(11.))
                                .text_color(rgb(ui().welcome_muted))
                                .child("RECENT"),
                        )
                        .children(recents),
                )
            })
    }

    fn status_text(&self, cx: &App) -> (String, String) {
        if self.root.is_none() {
            let (pos, syntax) = match self.active_editor().map(|e| e.read(cx)) {
                Some(ed) => {
                    let (l, c) = ed.caret_line_col();
                    (format!(", Line {l}, Column {c}"), ed.syntax_name.clone())
                }
                None => (String::new(), String::new()),
            };
            let left = match &self.message {
                Some(m) => m.to_string(),
                None => format!("No folder open{pos}"),
            };
            return (left, syntax);
        }
        let git = match &self.git {
            Some(g) => format!(
                "Git branch: {}, index: {}, working: {}",
                g.branch.as_deref().unwrap_or("(none)"),
                if g.index_clean { "✓" } else { "✗" },
                if g.working_clean { "✓" } else { "✗" },
            ),
            None => "No git repository".to_owned(),
        };
        let Some(ed) = self.active_editor().map(|e| e.read(cx)) else {
            return (git, String::new());
        };
        let (line, col) = ed.caret_line_col();
        let left = match &self.message {
            Some(m) => m.to_string(),
            None => match ed.blame_text() {
                Some(b) => format!("{git}, Line {line}, Column {col}      {b}"),
                None => format!("{git}, Line {line}, Column {col}"),
            },
        };
        let branch = self.git.as_ref().and_then(|g| g.branch.clone()).unwrap_or_default();
        (left, format!("{branch}      {}      {}", ed.buffer.indent().label(), ed.syntax_name))
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Window title: "<file> — <folder>", with the macOS edited dot.
        let folder = self
            .root
            .as_ref()
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "mide".to_owned());
        let (title, edited) = match self.active_editor().map(|e| e.read(cx)) {
            Some(ed) => (format!("{} — {folder}", ed.title()), ed.buffer.is_dirty()),
            None => (folder, false),
        };
        if title != self.last_title {
            window.set_window_title(&title);
            self.last_title = title;
        }
        window.set_window_edited(edited);
        if !edited && self.pending_quit {
            // Nothing left to lose: a later ⌘Q should quit immediately.
            if self.tabs.iter().all(|t| !t.read(cx).buffer.is_dirty()) {
                self.pending_quit = false;
            }
        }

        let (left, right) = self.status_text(cx);
        let problems = self.active_editor().map(|e| self.lsp_status(e.read(cx))).unwrap_or_default();
        let editor_area = match self.render_editors() {
            Some(panes) => panes,
            None => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(ui().editor_bg))
                .text_color(rgb(ui().empty_text))
                .text_size(px(13.))
                .child("Open a file from the sidebar"),
        };

        let conflict = self.active_editor().is_some_and(|e| e.read(cx).disk_conflict);
        let term_visible = self.show_term && !self.terminals.is_empty();
        let dock = self.layout.terminal_dock;
        let main_area = match (&self.git_view, self.show_git) {
            _ if self.root.is_none() && self.tabs.is_empty() && !term_visible => self.render_welcome(cx),
            (Some(view), true) => div().flex_1().min_h_0().child(view.clone()),
            _ => {
                let mut editor_col = div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_tabs(cx))
                    .children(conflict.then(|| self.render_conflict_bar(cx)))
                    .child(editor_area);
                if term_visible && dock == Dock::Bottom {
                    editor_col = editor_col
                        .child(self.resize_handle("rs-term-bottom", ResizeTarget::TerminalBottom, cx))
                        .child(self.render_terminal_pane(cx));
                }
                let mut row = div().flex_1().min_h_0().flex();
                if self.layout.show_sidebar && self.tree.is_some() {
                    row = row
                        .child(self.render_sidebar(cx))
                        .child(self.resize_handle("rs-sidebar", ResizeTarget::Sidebar, cx));
                }
                if term_visible && dock == Dock::Left {
                    row = row
                        .child(self.render_terminal_pane(cx))
                        .child(self.resize_handle("rs-term-left", ResizeTarget::TerminalLeft, cx));
                }
                row = row.child(editor_col);
                if term_visible && dock == Dock::Right {
                    row = row
                        .child(self.resize_handle("rs-term-right", ResizeTarget::TerminalRight, cx))
                        .child(self.render_terminal_pane(cx));
                }
                row
            }
        };
        let dragging_panel = term_visible && cx.has_active_drag();

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::find_in_files))
            .on_action(cx.listener(Self::open_folder_in_new_window))
            .on_action(cx.listener(|this, _: &StageHunk, _, cx| this.stage_hunk(cx)))
            .on_action(cx.listener(|this, _: &RevertHunk, _, cx| this.revert_hunk(cx)))
            .on_action(cx.listener(|this, _: &GoToDefinition, window, cx| this.go_to_definition(window, cx)))
            .on_action(cx.listener(|this, _: &GoToSymbol, window, cx| this.go_to_symbol(window, cx)))
            .on_action(cx.listener(|this, _: &FindReferences, window, cx| this.find_references(window, cx)))
            .on_action(cx.listener(|this, _: &RenameSymbol, window, cx| this.rename_symbol(window, cx)))
            .on_action(cx.listener(|this, _: &ShowProblems, window, cx| this.show_problems(window, cx)))
            .on_action(cx.listener(|this, _: &NextProblem, _, cx| this.goto_problem(true, cx)))
            .on_action(cx.listener(|this, _: &PrevProblem, _, cx| this.goto_problem(false, cx)))
            .on_action(cx.listener(|this, _: &NextChange, _, cx| {
                if let Some(ed) = this.active_editor().cloned() {
                    ed.update(cx, |ed, cx| ed.goto_change(true, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &PrevChange, _, cx| {
                if let Some(ed) = this.active_editor().cloned() {
                    ed.update(cx, |ed, cx| ed.goto_change(false, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SendSelectionToTerminal, window, cx| this.send_selection(window, cx)))
            .on_action(cx.listener(|this, _: &SendPathToTerminal, window, cx| {
                if let Some(p) = this.active_editor().and_then(|e| e.read(cx).path.clone()) {
                    let rel = this.relative_to_root(&p);
                    this.send_to_terminal(rel, true, window, cx);
                }
            }))
            .on_action(cx.listener(Self::new_file))
            .on_action(cx.listener(Self::close_active))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::prev_tab))
            .on_action(cx.listener(Self::quit))
            .on_action(cx.listener(Self::toggle_git))
            .on_action(cx.listener(Self::prompt_open_folder))
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| this.open_palette(PaletteKind::Files, window, cx)))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| {
                this.open_palette(PaletteKind::Commands, window, cx)
            }))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::new_terminal))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_theme))
            .on_action(cx.listener(|this, _: &SplitTerminal, window, cx| this.split_terminal(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleWrap, _, cx| this.toggle_wrap(cx)))
            .on_action(cx.listener(|this, _: &ToggleMinimap, _, cx| this.toggle_minimap(cx)))
            .on_action(cx.listener(|this, _: &SplitEditor, window, cx| this.split_editor(window, cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(Some(1.0), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(Some(-1.0), cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom(None, cx)))
            .on_action(cx.listener(|this, _: &GotoLine, window, cx| {
                if this.active_editor().is_some() {
                    this.open_palette(PaletteKind::GotoLine, window, cx);
                }
            }))
            .on_action(cx.listener(Self::close_folder))
            .on_mouse_move(cx.listener(Self::on_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .font_family(".SystemUIFont")
            .child(main_area)
            .child(
                div()
                    .h(px(22.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.))
                    .bg(rgb(ui().status_bg))
                    .text_color(rgb(ui().status_text))
                    .text_size(px(11.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(24.))
                            .child(
                                div()
                                    .id("status-left")
                                    .cursor_pointer()
                                    .hover(|h| h.text_color(rgb(ui().status_hover_text)))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.set_git_visible(!this.show_git, window, cx)
                                    }))
                                    .child(left),
                            )
                            // Problems from the language server: a click steps to the next one.
                            .when(!problems.is_empty(), |d| {
                                d.child(
                                    div()
                                        .id("status-problems")
                                        .cursor_pointer()
                                        .hover(|h| h.text_color(rgb(ui().status_hover_text)))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.goto_problem(true, cx)))
                                        .child(problems),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.))
                            .children(self.render_profile_chip(cx))
                            .child(right),
                    ),
            )
            .when(dragging_panel, |d| d.child(self.render_drop_zones(cx)))
            .children(self.render_ctx_menu(window.viewport_size(), cx))
            .children(self.search.clone().map(|search| {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .justify_center()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.close_palette(true);
                            this.refocus_after_palette(window, cx);
                            cx.notify();
                        }),
                    )
                    .child(div().child(search))
            }))
            .children(self.palette.clone().map(|palette| {
                // Full-window backdrop: clicking outside the palette dismisses it.
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .justify_center()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.close_palette(true);
                            this.refocus_after_palette(window, cx);
                            cx.notify();
                        }),
                    )
                    .child(div().child(palette))
            }))
    }
}

fn config_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/mide"))
}

/// One env file per window, so windows can use different profiles.
fn profile_file_path() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    config_dir().unwrap_or_default().join("run").join(format!("profile-{}-{n}.env", std::process::id()))
}

/// `file:///Users/me/My%20Project` -> `/Users/me/My Project`. Plain paths pass through.
/// `42`, `42:7` or `42,7` -> (line, column), both 1-based; the column defaults to 1.
fn parse_goto(text: &str) -> Option<(usize, usize)> {
    let mut parts = text.trim().split([':', ',']).map(str::trim);
    let line: usize = parts.next()?.parse().ok()?;
    let col: usize = match parts.next() {
        Some(c) if !c.is_empty() => c.parse().ok()?,
        _ => 1,
    };
    parts.next().is_none().then_some((line.max(1), col.max(1)))
}

pub fn url_to_path(url: &str) -> Option<PathBuf> {
    let raw = match url.strip_prefix("file://") {
        Some(rest) => rest.strip_prefix("localhost").unwrap_or(rest),
        None if url.starts_with('/') => url,
        None => return None,
    };
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(PathBuf::from(String::from_utf8_lossy(&out).into_owned()))
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.profile_file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_to_line_input_parsing() {
        assert_eq!(parse_goto("42"), Some((42, 1)));
        assert_eq!(parse_goto(" 42:7 "), Some((42, 7)));
        assert_eq!(parse_goto("12,3"), Some((12, 3)));
        assert_eq!(parse_goto("0"), Some((1, 1)));
        assert_eq!(parse_goto("5:"), Some((5, 1)));
        assert_eq!(parse_goto("abc"), None);
        assert_eq!(parse_goto("1:2:3"), None);
        assert_eq!(parse_goto(""), None);
    }

    #[test]
    fn file_urls_become_paths() {
        // A multi-byte char right after '%' must not panic.
        assert_eq!(url_to_path("file:///tmp/%é"), Some(PathBuf::from("/tmp/%é")));
        assert_eq!(url_to_path("file:///Users/me/My%20Project/"), Some(PathBuf::from("/Users/me/My Project/")));
        assert_eq!(url_to_path("file://localhost/tmp/a%2Bb.rs"), Some(PathBuf::from("/tmp/a+b.rs")));
        assert_eq!(url_to_path("/already/a/path"), Some(PathBuf::from("/already/a/path")));
        assert_eq!(url_to_path("https://example.com"), None);
        // Malformed escapes are kept literally rather than dropped.
        assert_eq!(url_to_path("file:///tmp/100%"), Some(PathBuf::from("/tmp/100%")));
        assert_eq!(url_to_path("file:///tmp/%zz"), Some(PathBuf::from("/tmp/%zz")));
        assert_eq!(url_to_path("file:///tmp/caf%C3%A9"), Some(PathBuf::from("/tmp/café")));
    }
}
