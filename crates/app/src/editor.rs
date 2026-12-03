//! The text editor view: GPU-painted lines, gutter, selections, carets, IME and
//! keyboard/mouse handling on top of `mide_core::Buffer`.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use gpui::{
    rgba, actions, div, fill, point, prelude::*, px, relative, size, App, Bounds, ClipboardItem, ContentMask,
    Context, CursorStyle, ElementId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    Focusable, Font, FontFeatures, FontStyle, FontWeight, GlobalElementId, Hsla, InspectorElementId,
    IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Render, ScrollWheelEvent, ShapedLine, SharedString, Style, TextRun, UTF16Selection,
    UnderlineStyle, Window, rgb,
};
use mide_core::conflict;
use mide_core::search::{self, Matcher, Query};
use mide_git::fileinfo::{self, BlameLine, Change, ChangeKind};
use mide_core::{Buffer, Motion, Selection};
use mide_lsp::{pos as lsp_pos, types::Position as LspPos, CompletionItem, Diagnostic, Severity};
use mide_syntax::{DocHighlighter, Rgb, Span, Syntaxes, Theme};

use crate::completion::{self, Menu};
use crate::display::{self, Map};
use crate::find_bar::{FindBar, FindEvent};
use crate::theme::ui;
use crate::fonts;
use crate::perf;

actions!(
    editor,
    [
        MoveLeft, MoveRight, MoveUp, MoveDown,
        SelectLeft, SelectRight, SelectUp, SelectDown,
        WordLeft, WordRight, SelectWordLeft, SelectWordRight,
        LineStart, LineEnd, SelectLineStart, SelectLineEnd,
        DocStart, DocEnd, SelectDocStart, SelectDocEnd,
        PageUp, PageDown, SelectPageUp, SelectPageDown,
        Backspace, Delete, DeleteWordBackward, Newline, Tab,
        Undo, Redo, SelectAll, Copy, Cut, Paste,
        Find, FindReplace, FindNext, FindPrev, UseSelectionForFind,
        SelectLine, DuplicateLine, DeleteLine, MoveLineUp, MoveLineDown, JoinLines,
        IndentLines, OutdentLines, ToggleComment, InsertLineAfter, InsertLineBefore,
        AddNextOccurrence, SelectAllOccurrences, TriggerCompletion, ShowHover, EditorEscape,
        ToggleFold, UnfoldAll,
    ]
);

/// Most matches highlighted at once; keeps searching responsive in huge files.
const MAX_MATCHES: usize = 10_000;
/// Buffers up to this many chars are searched on the UI thread (a few ms at most); bigger ones in the background.
const SYNC_FIND_CHARS: usize = 4_000_000;
/// Files bigger than this many chars are not sent to a language server (it would re-send the whole text on every pause).
pub const LSP_MAX_CHARS: usize = 3_000_000;
/// The overview strip: its width, and the height and column width of a line in it.
const MINIMAP_W: f32 = 86.0;
const MINIMAP_LINE: f32 = 3.0;
const MINIMAP_COL: f32 = 0.8;
/// Without wrapping, only the part of a longer line (in chars) that is in view gets laid out.
const LONG_LINE: usize = 10_000;
/// Background for every find match (the current one is also selected).
const FIND_MATCH_BG: u32 = 0x6b5a2a;

/// The line-comment marker for a language, as named by the syntax definitions.
pub fn comment_token(syntax: &str) -> &'static str {
    let s = syntax.to_ascii_lowercase();
    let has = |names: &[&str]| names.iter().any(|n| s.contains(n));
    // Short names must match exactly, or "Plain Text" would count as TeX.
    if has(&["python", "ruby", "shell", "bash", "yaml", "toml", "dockerfile", "makefile", "perl", "powershell", "nginx", "cmake", "gitignore", "elixir"])
        || s == "r"
        || s == "ini"
    {
        "#"
    } else if has(&["sql", "lua", "haskell", "ada"]) {
        "--"
    } else if has(&["lisp", "clojure", "scheme"]) {
        ";;"
    } else if has(&["vim"]) {
        "\""
    } else if has(&["latex", "matlab"]) || s == "tex" {
        "%"
    } else {
        "//"
    }
}

const TAB_SIZE: usize = 4;
/// Width of the scrollbar thumb (and its grab zone).
const SCROLLBAR_W: f32 = 10.0;
const GUTTER_PAD_LEFT: f32 = 12.0;
const GUTTER_PAD_RIGHT: f32 = 16.0;
/// Lines kept visible above/below the caret when scrolling to reveal it.
const SCROLL_MARGIN_LINES: f32 = 2.0;

pub fn hsla(c: Rgb) -> Hsla {
    gpui::rgb(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32).into()
}

fn font(bold: bool, italic: bool) -> Font {
    Font {
        family: fonts::editor_family(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: if bold { FontWeight::BOLD } else { FontWeight::NORMAL },
        style: if italic { FontStyle::Italic } else { FontStyle::Normal },
    }
}

// ---- tab expansion -----------------------------------------------------------

/// A line with tabs expanded to spaces, plus the byte/column mappings needed to
/// translate between buffer positions and shaped-text positions.
#[derive(Clone)]
struct Expanded {
    text: String,
    /// Display byte offset for every original byte offset (`len + 1` entries).
    map: Vec<usize>,
    /// `(orig_byte, display_start, display_end)` per char.
    chars: Vec<(usize, usize, usize)>,
}

impl Expanded {
    fn new(line: &str) -> Self {
        let mut text = String::with_capacity(line.len() + 8);
        let mut map = vec![0; line.len() + 1];
        let mut chars = Vec::with_capacity(line.len());
        let mut col = 0;
        for (b, ch) in line.char_indices() {
            let start = text.len();
            for k in 0..ch.len_utf8() {
                map[b + k] = start;
            }
            if ch == '\t' {
                let n = TAB_SIZE - col % TAB_SIZE;
                text.extend(std::iter::repeat_n(' ', n));
                col += n;
            } else {
                text.push(ch);
                col += 1;
            }
            chars.push((b, start, text.len()));
        }
        map[line.len()] = text.len();
        Self { text, map, chars }
    }

    fn display_of(&self, orig_byte: usize) -> usize {
        self.map[orig_byte.min(self.map.len() - 1)]
    }

    /// Original byte offset nearest to a display byte offset.
    fn orig_for_display(&self, d: usize, line_len: usize) -> usize {
        let idx = self.chars.partition_point(|c| c.1 <= d);
        let next = |i: usize| self.chars.get(i).map_or(line_len, |c| c.0);
        let Some(&(orig, start, end)) = idx.checked_sub(1).and_then(|i| self.chars.get(i)) else {
            return 0;
        };
        if d >= end || (d - start) * 2 >= (end - start) {
            next(idx)
        } else {
            orig
        }
    }
}

/// Leading whitespace width of a line, or `None` for a blank one (used to fold by indentation).
fn indent_of(buffer: &Buffer, line: usize) -> Option<usize> {
    buffer.with_line(line, |l| {
        let text = l.trim_start();
        (!text.is_empty()).then(|| l[..l.len() - text.len()].chars().map(|c| if c == '\t' { TAB_SIZE } else { 1 }).sum())
    })
}

fn byte_of_col(line: &str, col: usize) -> usize {
    line.char_indices().nth(col).map_or(line.len(), |(b, _)| b)
}

// ---- view state ----------------------------------------------------------------

/// One screen row: a whole line, one wrapped piece of it, or the part of a very long line in view.
#[derive(Clone)]
struct Row {
    shaped: ShapedLine,
    exp: Expanded,
    /// The text this row shows.
    line: String,
    /// The buffer line, and the char column where this row's text starts.
    no: usize,
    col0: usize,
    /// Horizontal position of the text relative to column 0 (non-zero inside a very long line).
    x0: Pixels,
    /// First row of its line (gets the line number), and last (its end is the line's end).
    first: bool,
    last: bool,
}

impl Row {
    fn end_col(&self) -> usize {
        self.col0 + self.line.chars().count()
    }

    /// X of buffer column `col` (clamped into the row), from the text's left edge.
    fn x(&self, col: usize) -> Pixels {
        let local = col.saturating_sub(self.col0);
        self.x0 + self.shaped.x_for_index(self.exp.display_of(byte_of_col(&self.line, local)))
    }

    /// Does the caret at (line, col) sit on this row?
    fn holds(&self, line: usize, col: usize) -> bool {
        self.no == line && col >= self.col0 && (col < self.end_col() || (self.last && col == self.end_col()))
    }
}

struct Layout {
    bounds: Bounds<Pixels>,
    /// Screen x where column 0 of the text starts (already includes -scroll_x).
    text_left: Pixels,
    first_row: usize,
    rows: Vec<Row>,
}

/// What a file looked like when we last read or wrote it; a different value later
/// means something else changed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSig {
    mtime: Option<SystemTime>,
    len: u64,
}

pub fn disk_sig(path: &Path) -> Option<DiskSig> {
    let m = std::fs::metadata(path).ok()?;
    Some(DiskSig { mtime: m.modified().ok(), len: m.len() })
}

/// What `check_disk` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskCheck {
    Unchanged,
    /// The buffer was clean, so it silently picked up the new text.
    Reloaded,
    /// The buffer has unsaved edits and the file changed too: the user must choose.
    Conflict,
    /// The file is gone.
    Deleted,
}

pub struct EditorView {
    pub buffer: Buffer,
    pub path: Option<PathBuf>,
    syntaxes: Arc<Syntaxes>,
    disk: Option<DiskSig>,
    /// The file changed on disk while this buffer has unsaved edits.
    pub disk_conflict: bool,
    pub syntax_name: String,
    /// Line numbers on/off (off for embedded boxes like the commit message).
    pub show_gutter: bool,
    highlighter: DocHighlighter,
    line_spans: BTreeMap<usize, Arc<Vec<Span>>>,
    /// Colors for a far-away window, computed from a warm-up (see `highlight_window`).
    /// Kept apart so they are dropped when the view moves on or the text changes.
    approx_spans: BTreeMap<usize, Arc<Vec<Span>>>,
    theme: Arc<Theme>,
    focus_handle: FocusHandle,
    scroll_y: f32,
    scroll_x: f32,
    layout: Option<Layout>,
    /// IME composition range (char offsets).
    marked: Option<Range<usize>>,
    selecting: bool,
    /// Dragging the scrollbar thumb: where inside the thumb it was grabbed (px).
    scroll_drag: Option<f32>,
    /// Git: the repository folder, the file as staged, how the buffer differs from it, and blame.
    repo_root: Option<PathBuf>,
    git_base: Option<Arc<String>>,
    pub changes: Arc<Vec<Change>>,
    changes_gen: u64,
    blame: Option<Arc<Vec<BlameLine>>>,
    reveal_cursor: bool,
    find_bar: Option<Entity<FindBar>>,
    /// The last query, kept so ⌘G works after the bar is closed.
    find_query: Query,
    find_matcher: Option<Matcher>,
    /// Sorted, non-overlapping char ranges highlighted while the bar is open.
    find_matches: Vec<Range<usize>>,
    /// Where the caret was when the bar opened; typing searches onward from here.
    find_origin: usize,
    /// Bumped for every search; a background search whose number is stale is dropped.
    find_gen: u64,
    /// What the language server reports for this file, sorted by position.
    pub diagnostics: Arc<Vec<Diagnostic>>,
    /// The completion menu, when open.
    completion: Option<Menu>,
    /// Counts completion requests; an answer to an old one is ignored.
    completion_seq: u64,
    /// Documentation shown at a char offset.
    hover: Option<(Arc<String>, usize)>,
    /// The offset the mouse is resting on, and a counter that restarts the dwell timer.
    mouse_rest: (Option<usize>, u64),
    /// Soft wrap long lines to the width of the view.
    wrap: bool,
    /// Header lines of folded blocks.
    folds: std::collections::BTreeSet<usize>,
    /// Which line each screen row shows; rebuilt when stale.
    map: Map,
    map_stale: bool,
    /// Columns that fit across the view, as last painted.
    wrap_cols: usize,
    /// Show the overview strip, and whether it is being dragged.
    minimap: bool,
    minimap_drag: bool,
    /// Set when an input arrives; cleared at the end of the paint it causes.
    last_input: Option<Instant>,
}

impl EditorView {
    pub fn new(
        buffer: Buffer,
        path: Option<PathBuf>,
        syntaxes: Arc<Syntaxes>,
        theme: Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> Self {
        let syntax_name = syntaxes.detect(path.as_deref(), &buffer.line(0));
        let highlighter = DocHighlighter::new(syntaxes.clone(), theme.clone(), &syntax_name);
        let disk = path.as_deref().and_then(disk_sig);
        Self {
            buffer,
            syntaxes,
            disk,
            disk_conflict: false,
            path,
            syntax_name,
            show_gutter: true,
            highlighter,
            line_spans: BTreeMap::new(),
            approx_spans: BTreeMap::new(),
            theme,
            focus_handle: cx.focus_handle(),
            scroll_y: 0.0,
            scroll_x: 0.0,
            layout: None,
            marked: None,
            selecting: false,
            scroll_drag: None,
            repo_root: None,
            git_base: None,
            changes: Arc::new(Vec::new()),
            changes_gen: 0,
            blame: None,
            reveal_cursor: false,
            find_bar: None,
            find_query: Query::default(),
            find_matcher: None,
            find_matches: Vec::new(),
            find_origin: 0,
            find_gen: 0,
            diagnostics: Arc::new(Vec::new()),
            completion: None,
            completion_seq: 0,
            hover: None,
            mouse_rest: (None, 0),
            wrap: false,
            folds: Default::default(),
            map: Map::default(),
            map_stale: true,
            wrap_cols: 80,
            minimap: false,
            minimap_drag: false,
            last_input: None,
        }
    }

    pub fn text(&self) -> String {
        self.buffer.text()
    }

    /// Replace the document with `text`, caret at the end.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.buffer = Buffer::from_text(text);
        let end = self.buffer.len_chars();
        self.buffer.set_cursor(end);
        self.line_spans.clear();
        self.approx_spans.clear();
        self.highlighter.invalidate_from(0);
        self.reveal_cursor = true;
        cx.emit(EditorEvent::TextChanged);
        cx.notify();
    }

    /// Replace the whole document with nothing (used after a commit).
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.buffer = Buffer::default();
        self.line_spans.clear();
        self.approx_spans.clear();
        self.highlighter.invalidate_from(0);
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.marked = None;
        cx.notify();
    }

    pub fn title(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "untitled".into())
    }

    /// 1-based (line, column) of the primary caret.
    pub fn caret_line_col(&self) -> (usize, usize) {
        let head = self.buffer.selections().last().map_or(0, |s| s.head);
        let (l, c) = self.buffer.line_col(head);
        (l + 1, c + 1)
    }

    pub fn save(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let path = self.path.clone().ok_or("This file has no name yet: use File ▸ Save As (⇧⌘S)")?;
        if self.disk_conflict {
            return Err("The file changed on disk: choose Reload or Keep Mine in the bar above first".into());
        }
        self.buffer.save(&path).map_err(|e| format!("Save failed: {e}"))?;
        self.disk = disk_sig(&path);
        cx.emit(EditorEvent::Saved);
        cx.notify();
        Ok(())
    }

    /// Write to a new path (Save As) and make that the document's file.
    pub fn save_as(&mut self, path: PathBuf, cx: &mut Context<Self>) -> Result<(), String> {
        self.buffer.save(&path).map_err(|e| format!("Save failed: {e}"))?;
        self.set_path(path, cx);
        Ok(())
    }

    /// Point this document at another file (after Save As or a rename in the sidebar).
    pub fn set_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.syntax_name = self.syntaxes.detect(Some(&path), &self.buffer.line(0));
        self.highlighter = DocHighlighter::new(self.syntaxes.clone(), self.theme.clone(), &self.syntax_name);
        self.line_spans.clear();
        self.approx_spans.clear();
        self.disk = disk_sig(&path);
        self.disk_conflict = false;
        self.path = Some(path);
        self.diagnostics = Arc::new(Vec::new());
        cx.emit(EditorEvent::TextChanged);
        cx.notify();
    }

    /// Compare with the file on disk and react (see `DiskCheck`).
    pub fn check_disk(&mut self, cx: &mut Context<Self>) -> DiskCheck {
        let Some(path) = self.path.clone() else { return DiskCheck::Unchanged };
        let now = disk_sig(&path);
        if now == self.disk {
            return DiskCheck::Unchanged;
        }
        let Some(now) = now else {
            self.disk = None;
            return DiskCheck::Deleted;
        };
        if self.buffer.is_dirty() {
            if !self.disk_conflict {
                self.disk_conflict = true;
                cx.notify();
            }
            return DiskCheck::Conflict;
        }
        match Buffer::open(&path) {
            Ok(fresh) => {
                self.replace_buffer(fresh);
                self.disk = Some(now);
                cx.emit(EditorEvent::TextChanged);
                cx.notify();
                DiskCheck::Reloaded
            }
            // Mid-write or unreadable right now; the next change event retries.
            Err(_) => DiskCheck::Unchanged,
        }
    }

    /// Throw away unsaved edits and read the file again.
    pub fn reload_from_disk(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let path = self.path.clone().ok_or("No file to reload")?;
        let fresh = Buffer::open(&path).map_err(|e| format!("Cannot reload: {e}"))?;
        self.replace_buffer(fresh);
        self.disk = disk_sig(&path);
        self.disk_conflict = false;
        cx.emit(EditorEvent::TextChanged);
        cx.notify();
        Ok(())
    }

    /// Keep the unsaved text; the next save overwrites the file on disk.
    pub fn keep_mine(&mut self, cx: &mut Context<Self>) {
        self.disk = self.path.as_deref().and_then(disk_sig);
        self.disk_conflict = false;
        cx.notify();
    }

    /// Swap in new text but stay where the caret was (by line and column).
    fn replace_buffer(&mut self, mut fresh: Buffer) {
        let (line, col) = self.buffer.line_col(self.buffer.selections().last().map_or(0, |s| s.head));
        let line = line.min(fresh.len_lines().saturating_sub(1));
        let at = fresh.offset_of(line, col.min(fresh.line_len(line)));
        fresh.set_cursor(at);
        self.buffer = fresh;
        self.folds.clear();
        self.map_stale = true;
        self.line_spans.clear();
        self.approx_spans.clear();
        self.highlighter.invalidate_from(0);
        self.marked = None;
        self.find_matches.clear();
        if self.find_bar.is_some() {
            self.find_origin = at;
        }
    }

    /// Replace the text with recovered, unsaved content (the buffer shows as modified).
    pub fn restore_unsaved(&mut self, text: &str, cx: &mut Context<Self>) {
        self.buffer.select_all();
        self.buffer.insert(text);
        self.after_edit(cx);
        self.buffer.set_cursor(0);
        self.scroll_y = 0.0;
    }

    /// Caret (0-based line, col) and vertical scroll, for the saved session.
    pub fn view_state(&self) -> (usize, usize, f32) {
        let head = self.buffer.selections().last().map_or(0, |s| s.head);
        let (l, c) = self.buffer.line_col(head);
        (l, c, self.scroll_y)
    }

    /// Put the caret at (line, col) and restore the scroll offset.
    pub fn restore_view(&mut self, line: usize, col: usize, scroll_y: f32) {
        let line = line.min(self.buffer.len_lines().saturating_sub(1));
        let at = self.buffer.offset_of(line, col.min(self.buffer.line_len(line)));
        self.buffer.set_cursor(at);
        self.scroll_y = scroll_y.max(0.0);
    }

    // ---- git: change markers, hunks, blame ----------------------------------------------

    /// Tell the editor which repository it lives in and (re)read its git state.
    pub fn set_repo(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.repo_root = root;
        self.refresh_git_info(cx);
    }

    /// Re-read the staged version of the file and its blame in the background.
    pub fn refresh_git_info(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(path)) = (self.repo_root.clone(), self.path.clone()) else { return };
        if !self.show_gutter {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (base, blame) = cx
                .background_executor()
                .spawn(async move {
                    let base = fileinfo::index_text(&root, &path).map(|t| t.replace("\r\n", "\n"));
                    let blame = base.as_ref().and_then(|_| fileinfo::blame(&root, &path).ok());
                    (base, blame)
                })
                .await;
            let _ = this.update(cx, |ed, cx| {
                ed.git_base = base.map(Arc::new);
                ed.blame = blame.map(Arc::new);
                ed.recompute_changes(cx, std::time::Duration::ZERO);
            });
        })
        .detach();
    }

    /// Diff the buffer against the staged text (after `delay`, so typing does not diff every key).
    fn recompute_changes(&mut self, cx: &mut Context<Self>, delay: std::time::Duration) {
        const MAX_CHARS: usize = 2_000_000;
        let Some(base) = self.git_base.clone() else {
            if !self.changes.is_empty() {
                self.changes = Arc::new(Vec::new());
                cx.notify();
            }
            return;
        };
        if self.buffer.len_chars() > MAX_CHARS || base.len() > MAX_CHARS {
            return;
        }
        self.changes_gen += 1;
        let generation = self.changes_gen;
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            // Snapshot the text on the UI thread (cheap), diff it elsewhere.
            let Ok(Some(text)) = this.update(cx, |ed, _| (ed.changes_gen == generation).then(|| ed.buffer.text())) else {
                return;
            };
            let changes = cx.background_executor().spawn(async move { fileinfo::diff_lines(&base, &text) }).await;
            let _ = this.update(cx, |ed, cx| {
                if ed.changes_gen == generation && *ed.changes != changes {
                    ed.changes = Arc::new(changes);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The change under the caret, with the staged text it differs from.
    pub fn change_at_caret(&self) -> Option<(Change, Arc<String>)> {
        let head = self.buffer.selections().last()?.head;
        let line = self.buffer.line_col(head).0;
        let c = self.changes.iter().find(|c| c.contains_line(line))?;
        Some((c.clone(), self.git_base.clone()?))
    }

    /// Put the staged text of `c` back into the buffer (undoable).
    pub fn revert_change(&mut self, c: &Change, cx: &mut Context<Self>) {
        let Some(base) = self.git_base.clone() else { return };
        let old = fileinfo::old_text(&base, c);
        let a = self.buffer.line_start(c.new.start);
        let b = self.buffer.line_start(c.new.end);
        self.buffer.set_selections(vec![Selection::new(a, b)]);
        self.edit(|buf| if old.is_empty() { buf.delete_selection() } else { buf.insert(&old) }, cx);
        self.buffer.set_cursor(a);
    }

    /// Jump the caret to the next (or previous) changed line.
    pub fn goto_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        let head = self.buffer.selections().last().map_or(0, |s| s.head);
        let line = self.buffer.line_col(head).0;
        let target = if forward {
            self.changes.iter().map(|c| c.new.start).find(|&s| s > line)
        } else {
            self.changes.iter().rev().map(|c| c.new.start).find(|&s| s < line)
        };
        if let Some(l) = target {
            let at = self.buffer.line_start(l.min(self.buffer.len_lines().saturating_sub(1)));
            self.buffer.set_cursor(at);
            self.touched(cx);
        }
    }

    /// "Author, 3 days ago: summary" for the caret line, when the file is saved and committed.
    pub fn blame_text(&self) -> Option<String> {
        if self.buffer.is_dirty() {
            return None;
        }
        let head = self.buffer.selections().last()?.head;
        let line = self.buffer.line_col(head).0;
        let b = self.blame.as_ref()?.get(line)?;
        if !b.committed {
            return Some("Not committed yet".to_owned());
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        Some(format!("{}, {}: {}", b.author, fileinfo::ago(now, b.time), b.summary))
    }

    // ---- language server ------------------------------------------------------------

    /// The text to send to a language server, or `None` for a file too big to keep in sync.
    pub fn lsp_text(&self) -> Option<String> {
        (self.buffer.len_chars() <= LSP_MAX_CHARS).then(|| self.buffer.text())
    }

    pub fn set_diagnostics(&mut self, mut list: Vec<Diagnostic>, cx: &mut Context<Self>) {
        list.sort_by_key(|d| (d.range.start.line, d.range.start.character));
        if *self.diagnostics != list {
            self.diagnostics = Arc::new(list);
            cx.notify();
        }
    }

    /// An offset as the language server wants it: 0-based line, UTF-16 column.
    pub fn lsp_position(&self, offset: usize) -> LspPos {
        let (line, col) = self.buffer.line_col(offset);
        LspPos { line: line as u32, character: lsp_pos::char_to_utf16(&self.buffer.line(line), col) as u32 }
    }

    /// The char offset for a server position, clamped into the document.
    pub fn offset_from_lsp(&self, p: LspPos) -> usize {
        crate::lsp::offset_in(&self.buffer, p)
    }

    /// Apply a server's edits (a rename) as one undo step.
    pub fn apply_lsp_edits(&mut self, edits: &[mide_lsp::TextEdit], cx: &mut Context<Self>) {
        let ranges = crate::lsp::edit_ranges(&self.buffer, edits);
        self.edit(|b| b.replace_ranges(ranges), cx);
    }

    /// The identifier around the caret.
    pub fn word_at_caret(&self) -> String {
        let head = self.buffer.selections().last().map_or(0, |s| s.head);
        let (line, col) = self.buffer.line_col(head);
        let chars: Vec<char> = self.buffer.line(line).chars().collect();
        let from = chars[..col.min(chars.len())].iter().rev().take_while(|&&c| completion::is_word(c)).count();
        let to = chars[col.min(chars.len())..].iter().take_while(|&&c| completion::is_word(c)).count();
        chars[col - from..(col + to).min(chars.len())].iter().collect()
    }

    /// Where the primary caret is, for language server requests.
    pub fn caret_lsp_position(&self) -> LspPos {
        self.lsp_position(self.buffer.selections().last().map_or(0, |s| s.head))
    }

    /// The most severe diagnostic under the caret (or touching it).
    pub fn diagnostic_at_caret(&self) -> Option<&Diagnostic> {
        let at = self.caret_lsp_position();
        let key = (at.line, at.character);
        self.diagnostics
            .iter()
            .filter(|d| (d.range.start.line, d.range.start.character) <= key && key <= (d.range.end.line, d.range.end.character))
            .min_by_key(|d| d.severity)
    }

    /// Move to the next (or previous) diagnostic, wrapping. False when there are none.
    pub fn goto_diagnostic(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let at = self.caret_lsp_position();
        let key = (at.line, at.character);
        let start = |d: &Diagnostic| (d.range.start.line, d.range.start.character);
        let list = &self.diagnostics;
        let target = if forward {
            list.iter().find(|d| start(d) > key).or(list.first())
        } else {
            list.iter().rev().find(|d| start(d) < key).or(list.last())
        };
        let Some(pos) = target.map(|d| d.range.start) else { return false };
        let at = self.offset_from_lsp(pos);
        self.goto_offset(at, cx);
        true
    }

    /// The parts of the git changes covered by the primary selection (or the caret's line), with
    /// the staged text they differ from.
    pub fn changes_in_selection(&self) -> Option<(Vec<Change>, Arc<String>)> {
        let s = *self.buffer.selections().last()?;
        let first = self.buffer.line_col(s.start()).0;
        let (mut last, col) = self.buffer.line_col(s.end());
        if col == 0 && last > first {
            last -= 1; // a selection ending at the start of a line does not include it
        }
        let parts: Vec<Change> = self.changes.iter().filter_map(|c| fileinfo::partial_change(c, &(first..last + 1))).collect();
        (!parts.is_empty()).then(|| (parts, self.git_base.clone().unwrap_or_default()))
    }

    fn conflicts(&self) -> Vec<conflict::Conflict> {
        let lines: Vec<String> = (0..self.buffer.len_lines()).map(|i| self.buffer.line(i)).collect();
        conflict::find(lines.iter().map(String::as_str))
    }

    /// Replace the conflict block around the caret with the chosen side. False if there is none.
    pub fn resolve_conflict(&mut self, keep: conflict::Keep, cx: &mut Context<Self>) -> bool {
        let line = self.buffer.line_col(self.buffer.selections().last().map_or(0, |s| s.head)).0;
        let Some(c) = self.conflicts().into_iter().find(|c| c.lines.contains(&line)) else { return false };
        let text = self.buffer.text();
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let new = conflict::resolution(&lines, &c, keep);
        let from = self.buffer.line_start(c.lines.start);
        let to = if c.lines.end < self.buffer.len_lines() { self.buffer.line_start(c.lines.end) } else { self.buffer.len_chars() };
        self.edit(|b| {
            b.replace_ranges(vec![(from..to, new)]);
            b.set_cursor(from);
        }, cx);
        true
    }

    /// Move to the next conflict block, wrapping. False if there is none.
    pub fn goto_next_conflict(&mut self, cx: &mut Context<Self>) -> bool {
        let line = self.buffer.line_col(self.buffer.selections().last().map_or(0, |s| s.head)).0;
        let found = self.conflicts();
        let Some(c) = found.iter().find(|c| c.lines.start > line).or(found.first()) else { return false };
        let at = self.buffer.line_start(c.lines.start);
        self.goto_offset(at, cx);
        true
    }

    /// Add another caret at a char offset (⌥-click, or ⌘-click in a file with no language server).
    pub fn add_cursor_at(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.marked = None;
        self.buffer.add_cursor(offset);
        self.touched(cx);
    }

    /// The line height changed by `ratio` (zoom): keep the same lines in view.
    pub fn rescale(&mut self, ratio: f32, cx: &mut Context<Self>) {
        self.scroll_y *= ratio;
        self.scroll_x *= ratio;
        cx.notify();
    }

    /// Put the caret at a char offset and scroll it into view.
    pub fn goto_offset(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.marked = None;
        self.buffer.set_cursor(offset);
        self.touched(cx);
    }

    // ---- wrapping and folding ----------------------------------------------------

    fn refresh_map(&mut self) {
        let lines = self.buffer.len_lines();
        let stale = self.map_stale || matches!(&self.map, Map::Lines { lines: n, .. } if *n != lines);
        if !stale {
            return;
        }
        let buffer = &self.buffer;
        let ranges: Vec<(usize, usize)> =
            self.folds.iter().filter_map(|&h| Some((h, display::fold_end(lines, h, |i| indent_of(buffer, i))?))).collect();
        let wrap = (self.wrap && self.show_gutter).then_some(self.wrap_cols);
        self.map = Map::build(lines, &ranges, wrap, |i| buffer.line(i));
        self.map_stale = false;
    }

    /// Open any fold hiding `line`.
    fn unfold_to(&mut self, line: usize) {
        self.refresh_map();
        if !self.map.is_hidden(line) {
            return;
        }
        let buffer = &self.buffer;
        let lines = buffer.len_lines();
        self.folds.retain(|&h| !(h < line && display::fold_end(lines, h, |i| indent_of(buffer, i)).is_some_and(|end| line <= end)));
        self.map_stale = true;
        self.refresh_map();
    }

    pub fn set_wrap(&mut self, wrap: bool, cx: &mut Context<Self>) {
        if self.wrap != wrap {
            self.wrap = wrap;
            self.map_stale = true;
            self.scroll_x = 0.0;
            self.touched(cx);
        }
    }

    pub fn set_minimap(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.minimap != on {
            self.minimap = on;
            cx.notify();
        }
    }

    /// The strip's left edge on screen, when it is shown.
    fn minimap_left(&self) -> Option<f32> {
        let l = self.layout.as_ref()?;
        (self.minimap && self.show_gutter).then(|| f32::from(l.bounds.right()) - SCROLLBAR_W - MINIMAP_W)
    }

    /// Centre the view on the row drawn at height `y` of the strip.
    fn minimap_scroll_to(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(l) = self.layout.as_ref() else { return };
        let height = f32::from(l.bounds.size.height);
        let first = minimap_first(self.map.len(), height, self.scroll_y / fonts::line_height());
        let row = first as f32 + (y - f32::from(l.bounds.top())) / MINIMAP_LINE;
        self.scroll_y = row.max(0.0) * fonts::line_height() - height / 2.0;
        self.clamp_scroll();
        cx.notify();
    }

    /// Fold the block the caret's line opens (or the one around it); unfold if it is folded.
    pub fn toggle_fold(&mut self, cx: &mut Context<Self>) {
        let line = self.buffer.line_col(self.buffer.selections().last().map_or(0, |s| s.head)).0;
        if self.folds.remove(&line) {
            self.map_stale = true;
            return self.touched(cx);
        }
        let buffer = &self.buffer;
        let lines = buffer.len_lines();
        let header = (0..=line)
            .rev()
            .find(|&h| display::fold_end(lines, h, |i| indent_of(buffer, i)).is_some_and(|end| h == line || line <= end));
        let Some(header) = header else { return };
        self.folds.insert(header);
        self.map_stale = true;
        if header != line {
            let end = self.buffer.offset_of(header, usize::MAX / 2);
            self.buffer.set_cursor(end);
        }
        self.touched(cx);
    }

    pub fn unfold_all(&mut self, cx: &mut Context<Self>) {
        self.folds.clear();
        self.map_stale = true;
        self.touched(cx);
    }

    /// Up or down by one screen row inside wrapped text.
    fn move_visual(&mut self, down: bool, extend: bool) {
        let head = self.buffer.selections().last().map_or(0, |s| s.head);
        let (line, col) = self.buffer.line_col(head);
        let row = self.map.row_of(line, col);
        let across = col - self.map.seg(row).start.min(col);
        let target = if down { (row + 1).min(self.map.len() - 1) } else { row.saturating_sub(1) };
        if target == row {
            // Already on the first or last row: go to the very start or end, like unwrapped text.
            let to = if down { self.buffer.len_chars() } else { 0 };
            if extend {
                self.buffer.extend_primary_to(to);
            } else {
                self.buffer.set_cursor(to);
            }
            return;
        }
        let seg = self.map.seg(target);
        let len = self.buffer.line_len(seg.line);
        let limit = if seg.end == usize::MAX { len } else { seg.end.saturating_sub(1).min(len) };
        let to = self.buffer.offset_of(seg.line, (seg.start + across).min(limit));
        if extend {
            self.buffer.extend_primary_to(to);
        } else {
            self.buffer.set_cursor(to);
        }
    }

    // ---- completion and hover --------------------------------------------------

    /// The single bare caret completion works with, and where its word starts.
    fn completion_spot(&self) -> Option<(usize, usize)> {
        let sels = self.buffer.selections();
        let [s] = sels else { return None };
        if !s.is_empty() || !self.show_gutter {
            return None;
        }
        let (line, col) = self.buffer.line_col(s.head);
        let before: Vec<char> = self.buffer.line(line).chars().take(col).collect();
        let word = before.iter().rev().take_while(|&&c| completion::is_word(c)).count();
        Some((s.head - word, s.head))
    }

    fn want_completions(&mut self, cx: &mut Context<Self>) {
        self.completion_seq += 1;
        cx.emit(EditorEvent::CompletionWanted(self.completion_seq));
    }

    /// A character was typed: narrow the open menu, or ask for one.
    fn completion_after_typing(&mut self, typed: char, cx: &mut Context<Self>) {
        if !(completion::is_word(typed) || matches!(typed, '.' | ':' | '>')) {
            self.completion = None;
            return;
        }
        let Some((_, head)) = self.completion_spot() else { return };
        let (line, col) = self.buffer.line_col(head);
        let before: String = self.buffer.line(line).chars().take(col).collect();
        if !completion::is_word(typed) {
            self.completion = None;
        }
        if self.completion.is_none() && completion::should_trigger(&before) {
            self.want_completions(cx);
        }
    }

    /// Keep the open menu in step with the text, or close it.
    fn refresh_completion(&mut self) {
        let spot = self.completion_spot();
        if let Some(menu) = self.completion.as_mut() {
            let keep = match spot {
                Some((start, head)) if start == menu.start => menu.refilter(&self.buffer.slice(start, head)),
                _ => false,
            };
            if !keep {
                self.completion = None;
            }
        }
    }

    /// The server's answer to `CompletionWanted(seq)`.
    pub fn show_completions(&mut self, seq: u64, items: Vec<CompletionItem>, cx: &mut Context<Self>) {
        if seq != self.completion_seq {
            return;
        }
        let Some((start, head)) = self.completion_spot() else { return };
        self.completion = Menu::new(items, start, &self.buffer.slice(start, head));
        self.hover = None;
        cx.notify();
    }

    fn accept_completion(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.completion.take() else { return };
        let Some((start, head)) = self.completion_spot() else { return };
        let item = menu.current();
        // The server may want more than the word replaced (but never past the caret, or another line).
        let from = item
            .replace
            .map(|r| self.offset_from_lsp(r.start))
            .filter(|&o| o <= head && self.buffer.line_col(o).0 == self.buffer.line_col(head).0)
            .unwrap_or(start);
        let text = item.insert_text.clone();
        self.edit(|b| {
            b.set_selections(vec![Selection::new(from, head)]);
            b.insert(&text);
        }, cx);
    }

    pub fn show_hover(&mut self, offset: usize, text: String, cx: &mut Context<Self>) {
        let clean: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with("```")).collect();
        let clean = clean.join("\n").trim().to_owned();
        if !clean.is_empty() && self.completion.is_none() {
            self.hover = Some((Arc::new(clean), offset.min(self.buffer.len_chars())));
            cx.notify();
        }
    }

    fn close_popups(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.completion.take().is_some() | self.hover.take().is_some();
        self.completion_seq += 1;
        self.mouse_rest = (None, self.mouse_rest.1 + 1);
        if had {
            cx.notify();
        }
        had
    }

    /// The mouse rests over `offset` (or left the text): after a pause, ask for documentation.
    fn mouse_rests_on(&mut self, offset: Option<usize>, cx: &mut Context<Self>) {
        if self.mouse_rest.0 == offset {
            return;
        }
        self.mouse_rest = (offset, self.mouse_rest.1 + 1);
        if self.hover.take().is_some() {
            cx.notify();
        }
        let Some(offset) = offset else { return };
        let generation = self.mouse_rest.1;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
            let _ = this.update(cx, |ed, cx| {
                if ed.mouse_rest.1 == generation && ed.completion.is_none() {
                    cx.emit(EditorEvent::HoverWanted(offset));
                }
            });
        })
        .detach();
    }

    /// The menu or documentation box, placed by the text it belongs to.
    fn render_popup(&self) -> Option<gpui::Div> {
        let anchor = self.completion.as_ref().map(|m| m.start).or_else(|| self.hover.as_ref().map(|h| h.1))?;
        let l = self.layout.as_ref()?;
        let (x, line) = self.x_for_offset(anchor)?;
        let lh = fonts::line_height();
        let u = ui();
        let top = (line as f32) * lh - self.scroll_y;
        let height = f32::from(l.bounds.size.height);
        let rows = match &self.completion {
            Some(m) => m.visible().count() as f32,
            None => self.hover.as_ref()?.0.lines().count().min(16) as f32,
        };
        let wanted = rows * lh + 12.0;
        // Below the line, or above it when there is no room.
        let y = if top + lh + wanted <= height || top < wanted { top + lh } else { top - wanted };
        let left = f32::from(x - l.bounds.left()).clamp(0.0, (f32::from(l.bounds.size.width) - 460.0).max(0.0));
        let panel = div()
            .absolute()
            .left(px(left))
            .top(px(y))
            .w(px(460.))
            .py(px(4.))
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(u.pal_border))
            .bg(rgb(u.pal_bg))
            .shadow_lg()
            .text_color(rgb(u.pal_text))
            .text_size(px(fonts::editor_size()))
            .font_family(fonts::editor_family())
            .occlude();
        Some(match &self.completion {
            Some(m) => panel.children(m.visible().map(|(on, item)| {
                div()
                    .h(px(lh))
                    .px(px(8.))
                    .flex()
                    .justify_between()
                    .gap(px(12.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .when(on, |d| d.bg(rgb(u.accent)).text_color(rgb(u.on_accent)))
                    .child(item.label.clone())
                    .child(div().overflow_hidden().text_color(rgb(if on { u.on_accent } else { u.pal_muted })).child(item.detail.clone().unwrap_or_default()))
            })),
            None => panel.px(px(8.)).children(self.hover.as_ref()?.0.lines().take(16).map(|line| {
                div().min_h(px(lh)).overflow_hidden().whitespace_nowrap().child(line.to_owned())
            })),
        })
    }

    // ---- change bookkeeping --------------------------------------------------

    fn after_edit(&mut self, cx: &mut Context<Self>) {
        let line = self.buffer.last_edit_line();
        self.highlighter.invalidate_from(line);
        let _ = self.line_spans.split_off(&line);
        self.approx_spans.clear();
        self.blame = None; // line numbers moved; blame returns after the next save
        self.recompute_changes(cx, std::time::Duration::from_millis(200));
        if self.find_bar.is_some() {
            self.recompute_find(false, cx); // the matches moved with the text
        }
        cx.emit(EditorEvent::TextChanged);
        self.hover = None;
        // Folds below the edit may no longer line up with the text.
        let edited = self.buffer.last_edit_line();
        self.folds.retain(|&h| h < edited);
        self.map_stale = true;
        self.refresh_completion();
        self.touched(cx);
    }

    fn touched(&mut self, cx: &mut Context<Self>) {
        self.reveal_cursor = true;
        self.last_input = Some(Instant::now());
        cx.notify();
    }

    // ---- find & replace ------------------------------------------------------------------

    fn select_range(&mut self, r: Range<usize>, cx: &mut Context<Self>) {
        self.marked = None;
        self.buffer.set_selections(vec![Selection::new(r.start, r.end)]);
        self.touched(cx);
    }

    fn set_find_status(&mut self, text: String, is_error: bool, cx: &mut Context<Self>) {
        if let Some(bar) = &self.find_bar {
            bar.update(cx, |b, cx| b.set_status(text, is_error, cx));
        }
    }

    fn current_match_index(&self) -> Option<usize> {
        let s = self.buffer.selections().last()?;
        let i = self.find_matches.binary_search_by_key(&s.start(), |r| r.start).ok()?;
        (self.find_matches[i].end == s.end()).then_some(i)
    }

    fn update_find_status(&mut self, cx: &mut Context<Self>) {
        if self.find_matcher.is_none() {
            return;
        }
        let n = self.find_matches.len();
        let plus = if n >= MAX_MATCHES { "+" } else { "" };
        let (text, none) = match (n, self.current_match_index()) {
            (0, _) => ("No results".to_owned(), true),
            (_, Some(i)) => (format!("{} of {n}{plus}", i + 1), false),
            _ => (format!("{n}{plus} matches"), false),
        };
        self.set_find_status(text, none, cx);
    }

    /// Re-run the search for the current query. With `jump`, select the first match at
    /// or after where the bar was opened (so typing homes in on the nearest result).
    fn recompute_find(&mut self, jump: bool, cx: &mut Context<Self>) {
        self.find_gen += 1;
        match Matcher::new(&self.find_query) {
            Err(msg) => {
                self.find_matcher = None;
                self.find_matches.clear();
                self.set_find_status(msg, true, cx);
            }
            Ok(None) => {
                self.find_matcher = None;
                self.find_matches.clear();
                self.set_find_status(String::new(), false, cx);
            }
            Ok(Some(m)) if self.buffer.len_chars() > SYNC_FIND_CHARS => {
                // Search a snapshot of the rope (O(1) clone) off the UI thread; typing stays smooth.
                self.find_matches.clear();
                self.find_matcher = Some(m.clone());
                self.set_find_status("Searching…".into(), false, cx);
                let (rope, origin, generation) = (self.buffer.rope().clone(), self.find_origin, self.find_gen);
                cx.spawn(async move |this, cx| {
                    let (matches, first) = cx
                        .background_executor()
                        .spawn(async move {
                            let all = search::find_all_in(&rope, &m, MAX_MATCHES);
                            let first = if jump { search::find_next_in(&rope, &m, origin, true) } else { None };
                            (all, first)
                        })
                        .await;
                    let _ = this.update(cx, |ed, cx| {
                        if ed.find_gen != generation {
                            return; // the query or the text changed meanwhile; a newer search owns the result
                        }
                        ed.find_matches = matches;
                        if let Some(r) = first {
                            ed.select_range(r, cx);
                        }
                        ed.update_find_status(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            Ok(Some(m)) => {
                self.find_matches = search::find_all(&self.buffer, &m, MAX_MATCHES);
                if jump {
                    if let Some(r) = search::find_next(&self.buffer, &m, self.find_origin, true) {
                        self.select_range(r, cx);
                    }
                }
                self.find_matcher = Some(m);
                self.update_find_status(cx);
            }
        }
        cx.notify();
    }

    fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A one-line selection becomes the search text, like every editor.
        let sel = self.buffer.selected_text();
        if !sel.is_empty() && !sel.contains('\n') && sel.chars().count() <= 200 {
            self.find_query.text = sel;
        }
        self.find_origin = self.buffer.selections().last().map_or(0, |s| s.start());
        let text = self.find_query.text.clone();
        match self.find_bar.clone() {
            Some(bar) => bar.update(cx, |b, cx| {
                b.set_find_text(&text, cx);
                if replace {
                    b.show_replace(true, true, cx);
                }
            }),
            None => {
                let q = self.find_query.clone();
                let bar = cx.new(|cx| FindBar::new(&q, replace, cx));
                cx.subscribe_in(&bar, window, |this, _, ev: &FindEvent, window, cx| this.on_find_event(*ev, window, cx))
                    .detach();
                self.find_bar = Some(bar);
            }
        }
        if let Some(bar) = &self.find_bar {
            window.focus(&bar.read(cx).focus_handle(cx));
        }
        self.recompute_find(false, cx);
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_gen += 1;
        self.find_bar = None;
        self.find_matches.clear();
        self.find_matcher = None;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn on_find_event(&mut self, ev: FindEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(bar) = &self.find_bar {
            self.find_query = bar.read(cx).query();
        }
        match ev {
            FindEvent::QueryChanged => self.recompute_find(true, cx),
            FindEvent::Next => self.find_step(true, cx),
            FindEvent::Prev => self.find_step(false, cx),
            FindEvent::ReplaceOne => self.replace_one(cx),
            FindEvent::ReplaceAll => self.replace_all(cx),
            FindEvent::Close => self.close_find(window, cx),
        }
    }

    /// Select the next (or previous) match, wrapping around. Works with the bar closed.
    fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Ok(Some(m)) = Matcher::new(&self.find_query) else { return };
        let sel = *self.buffer.selections().last().expect("never empty");
        let hit = if forward {
            search::find_next(&self.buffer, &m, sel.end(), true)
        } else {
            search::find_prev(&self.buffer, &m, sel.start(), true)
        };
        match hit {
            Some(r) => self.select_range(r, cx),
            None => self.set_find_status("No results".into(), true, cx),
        }
        self.update_find_status(cx);
    }

    fn replace_one(&mut self, cx: &mut Context<Self>) {
        let Some(template) = self.find_bar.as_ref().map(|b| b.read(cx).replacement().to_owned()) else { return };
        let Ok(Some(m)) = Matcher::new(&self.find_query) else { return };
        let sel = *self.buffer.selections().last().expect("never empty");
        // Only replace if the selection really is a match; otherwise just move to the next one.
        let on_match = !sel.is_empty()
            && search::find_next(&self.buffer, &m, sel.start(), false).is_some_and(|r| r.start == sel.start() && r.end == sel.end());
        if on_match {
            let new = m.replacement(&self.buffer.slice(sel.start(), sel.end()), &template);
            self.buffer.replace_ranges(vec![(sel.start()..sel.end(), new)]);
            self.after_edit(cx);
        }
        self.find_step(true, cx);
    }

    fn replace_all(&mut self, cx: &mut Context<Self>) {
        let Some(template) = self.find_bar.as_ref().map(|b| b.read(cx).replacement().to_owned()) else { return };
        let Ok(Some(m)) = Matcher::new(&self.find_query) else { return };
        let n = search::replace_all(&mut self.buffer, &m, &template);
        self.after_edit(cx);
        let msg = if n == 0 { "No results".to_owned() } else { format!("Replaced {n} match{}", if n == 1 { "" } else { "es" }) };
        self.set_find_status(msg, n == 0, cx);
    }

    fn use_selection_for_find(&mut self, cx: &mut Context<Self>) {
        let sel = self.buffer.selected_text();
        if sel.is_empty() || sel.contains('\n') {
            return;
        }
        self.find_query.text = sel.clone();
        if let Some(bar) = self.find_bar.clone() {
            bar.update(cx, |b, cx| b.set_find_text(&sel, cx));
            self.recompute_find(false, cx);
        }
    }

    /// Scripted typing for `MIDE_PERF_TYPING`: mostly characters, a newline now and then.
    pub fn perf_type(&mut self, i: usize, cx: &mut Context<Self>) {
        let text = if i % 40 == 39 { "\n" } else { "x" };
        self.edit(|b| b.insert(text), cx);
    }

    /// Scripted scrolling for `MIDE_PERF_TYPING`.
    pub fn perf_scroll(&mut self, lines: f32, cx: &mut Context<Self>) {
        self.scroll_y += lines * fonts::line_height();
        self.clamp_scroll();
        self.last_input = Some(Instant::now());
        cx.notify();
    }

    /// Move the caret to a 1-based line and column.
    pub fn goto(&mut self, line: usize, col: usize, cx: &mut Context<Self>) {
        self.marked = None;
        self.buffer.goto_line(line, col);
        self.touched(cx);
    }

    fn do_move(&mut self, m: Motion, extend: bool, cx: &mut Context<Self>) {
        // With the completion menu open, up and down move through it.
        if let (Some(menu), Motion::Up(1) | Motion::Down(1), false) = (self.completion.as_mut(), m, extend) {
            menu.step(matches!(m, Motion::Down(_)));
            cx.notify();
            return;
        }
        self.close_popups(cx);
        self.marked = None;
        self.refresh_map();
        let vertical = matches!(m, Motion::Up(_) | Motion::Down(_));
        if matches!(self.map, Map::Wrapped(_)) && matches!(m, Motion::Up(1) | Motion::Down(1)) && self.buffer.selections().len() == 1 {
            self.move_visual(matches!(m, Motion::Down(_)), extend);
        } else {
            self.buffer.move_selections(m, extend);
            // Moving vertically steps over folded blocks instead of opening them.
            for _ in 0..self.buffer.len_lines() {
                let line = self.buffer.line_col(self.buffer.selections().last().map_or(0, |s| s.head)).0;
                if !vertical || !self.map.is_hidden(line) {
                    break;
                }
                let before = self.buffer.selections().last().map(|s| s.head);
                self.buffer.move_selections(if matches!(m, Motion::Up(_)) { Motion::Up(1) } else { Motion::Down(1) }, extend);
                if before == self.buffer.selections().last().map(|s| s.head) {
                    break;
                }
            }
        }
        self.touched(cx);
    }

    fn page_lines(&self) -> usize {
        self.layout
            .as_ref()
            .map_or(20, |l| ((f32::from(l.bounds.size.height) / fonts::line_height()) as usize).saturating_sub(1).max(1))
    }

    fn edit(&mut self, f: impl FnOnce(&mut Buffer), cx: &mut Context<Self>) {
        self.marked = None;
        f(&mut self.buffer);
        self.after_edit(cx);
    }

    /// Make sure spans for `first..first+count` are cached.
    fn ensure_spans(&mut self, first: usize, count: usize) {
        let missing: Vec<usize> = (first..first + count)
            .filter(|i| !self.line_spans.contains_key(i) && !self.approx_spans.contains_key(i))
            .collect();
        let (Some(&lo), Some(&last)) = (missing.first(), missing.last()) else { return };
        let buf = &self.buffer;
        let h = self.highlighter.highlight_window(lo, last + 1 - lo, |i| buf.line(i));
        let target = if h.approximate { &mut self.approx_spans } else { &mut self.line_spans };
        for (k, spans) in h.lines.into_iter().enumerate() {
            target.insert(lo + k, Arc::new(spans));
        }
        // Approximate colors only live while the view stays near them.
        let near = first.saturating_sub(count * 4)..first + count * 5;
        self.approx_spans.retain(|k, _| near.contains(k));
        if self.line_spans.len() > 6000 {
            self.line_spans.retain(|k, _| (first.saturating_sub(500)..first + count + 500).contains(k));
        }
    }

    fn clamp_scroll(&mut self) {
        self.refresh_map();
        let max_y = (self.map.len().saturating_sub(1)) as f32 * fonts::line_height();
        self.scroll_y = self.scroll_y.clamp(0.0, max_y.max(0.0));
        self.scroll_x = self.scroll_x.max(0.0);
    }

    // ---- mouse -----------------------------------------------------------------

    fn offset_for_point(&self, pos: Point<Pixels>) -> Option<usize> {
        let l = self.layout.as_ref()?;
        let rel_y = f32::from(pos.y - l.bounds.top()) + self.scroll_y;
        let index = ((rel_y / fonts::line_height()).floor().max(0.0) as usize).min(self.map.len().saturating_sub(1));
        match index.checked_sub(l.first_row).and_then(|i| l.rows.get(i)) {
            Some(row) => {
                let d = row.shaped.closest_index_for_x(pos.x - l.text_left - row.x0);
                let b = row.exp.orig_for_display(d, row.line.len());
                let mut col = row.col0 + row.line[..b].chars().count();
                if !row.last && col >= row.end_col() {
                    col = row.end_col().saturating_sub(1); // stay on the clicked row
                }
                Some(self.buffer.offset_of(row.no, col))
            }
            None => {
                let seg = self.map.seg(index);
                Some(self.buffer.offset_of(seg.line, seg.start))
            }
        }
    }

    /// Vertical scrollbar: (track top in window px, track height, thumb offset in track, thumb height,
    /// max scroll). `None` when the whole document fits or the editor has not been laid out yet.
    fn scrollbar(&self) -> Option<(f32, f32, f32, f32, f32)> {
        if !self.show_gutter {
            return None;
        }
        let l = self.layout.as_ref()?;
        let track = f32::from(l.bounds.size.height);
        let max_y = self.map.len().saturating_sub(1) as f32 * fonts::line_height();
        if max_y <= 0.0 || track <= 0.0 {
            return None;
        }
        let total = max_y + track;
        let thumb = (track * track / total).max(28.0).min(track);
        let at = (self.scroll_y / max_y).clamp(0.0, 1.0) * (track - thumb);
        Some((f32::from(l.bounds.top()), track, at, thumb, max_y))
    }

    fn on_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle);
        cx.emit(EditorEvent::Focused);
        self.close_popups(cx);
        if let Some(left) = self.minimap_left() {
            let x = f32::from(e.position.x);
            if x >= left && x < left + MINIMAP_W {
                self.minimap_drag = true;
                return self.minimap_scroll_to(f32::from(e.position.y), cx);
            }
        }
        if let (Some((top, _track, at, thumb, _)), Some(l)) = (self.scrollbar(), self.layout.as_ref()) {
            if f32::from(e.position.x) >= f32::from(l.bounds.right()) - SCROLLBAR_W - 2.0 {
                let y = f32::from(e.position.y) - top;
                // Grab the thumb where it is; a click on the empty track centres it there.
                let grab = if y >= at && y <= at + thumb { y - at } else { thumb / 2.0 };
                self.scroll_drag = Some(grab);
                self.drag_scroll_to(y, cx);
                return;
            }
        }
        let Some(off) = self.offset_for_point(e.position) else { return };
        self.marked = None;
        if e.click_count == 1 && e.modifiers.platform && !e.modifiers.shift {
            cx.emit(EditorEvent::CmdClick(off));
            return;
        }
        self.selecting = true;
        match e.click_count {
            1 if e.modifiers.shift => self.buffer.extend_primary_to(off),
            1 if e.modifiers.alt => self.buffer.add_cursor(off),
            1 => self.buffer.set_cursor(off),
            2 => self.buffer.select_word_at(off),
            _ => self.buffer.select_line_at(off),
        }
        self.touched(cx);
    }

    fn on_right_click(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_gutter {
            return;
        }
        window.focus(&self.focus_handle);
        // Like most editors: right-clicking outside the selection moves the caret there first.
        if let Some(off) = self.offset_for_point(e.position) {
            let inside = self.buffer.selections().iter().any(|s| !s.is_empty() && s.start() <= off && off <= s.end());
            if !inside {
                self.buffer.set_cursor(off);
                self.touched(cx);
            }
        }
        cx.emit(EditorEvent::ContextMenu(e.position));
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.minimap_drag = false;
        self.selecting = false;
        self.scroll_drag = None;
    }

    /// Scroll so the thumb's grab point sits at `y` (pixels below the track top).
    fn drag_scroll_to(&mut self, y: f32, cx: &mut Context<Self>) {
        let (Some(grab), Some((_, track, _, thumb, max_y))) = (self.scroll_drag, self.scrollbar()) else { return };
        let room = (track - thumb).max(1.0);
        self.scroll_y = ((y - grab) / room).clamp(0.0, 1.0) * max_y;
        self.clamp_scroll();
        cx.notify();
    }

    fn on_mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.scroll_drag.is_some() {
            if let Some((top, ..)) = self.scrollbar() {
                self.drag_scroll_to(f32::from(e.position.y) - top, cx);
            }
            return;
        }
        if self.minimap_drag {
            return self.minimap_scroll_to(f32::from(e.position.y), cx);
        }
        if !self.selecting {
            let over_word = self
                .offset_for_point(e.position)
                .filter(|&o| o < self.buffer.len_chars() && completion::is_word(self.buffer.rope().char(o)));
            self.mouse_rests_on(over_word, cx);
            return;
        }
        if let Some(off) = self.offset_for_point(e.position) {
            self.buffer.extend_primary_to(off);
            self.touched(cx);
        }
    }

    fn on_scroll(&mut self, e: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.close_popups(cx);
        let d = e.delta.pixel_delta(px(fonts::line_height()));
        self.scroll_y -= f32::from(d.y);
        self.scroll_x -= f32::from(d.x);
        self.clamp_scroll();
        cx.notify();
    }

    // ---- clipboard ---------------------------------------------------------------

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.copy_text();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Selected text, or the current line(s) when nothing is selected.
    fn copy_text(&self) -> String {
        let sel = self.buffer.selected_text();
        if !sel.is_empty() {
            return sel;
        }
        let mut lines: Vec<usize> =
            self.buffer.selections().iter().map(|s| self.buffer.line_col(s.head).0).collect();
        lines.dedup();
        lines.iter().map(|&l| format!("{}\n", self.buffer.line(l))).collect()
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.copy_text();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if self.buffer.selections().iter().all(|s| s.is_empty()) {
            // No selection: cut whole lines.
            let sels: Vec<Selection> = {
                let b = &self.buffer;
                b.selections()
                    .iter()
                    .map(|s| {
                        let (line, _) = b.line_col(s.head);
                        let start = b.line_start(line);
                        let end = if line + 1 < b.len_lines() { b.line_start(line + 1) } else { b.len_chars() };
                        Selection::new(start, end)
                    })
                    .collect()
            };
            self.buffer.set_selections(sels);
        }
        self.edit(|b| b.delete_selection(), cx);
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
            self.edit(|b| b.insert(&text), cx);
        }
    }

    // ---- IME helpers -----------------------------------------------------------------

    fn utf16_to_char(&self, u: usize) -> usize {
        let r = self.buffer.rope();
        r.utf16_cu_to_char(u.min(r.len_utf16_cu()))
    }

    fn char_to_utf16(&self, c: usize) -> usize {
        let r = self.buffer.rope();
        r.char_to_utf16_cu(c.min(r.len_chars()))
    }

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.utf16_to_char(r.start)..self.utf16_to_char(r.end)
    }

    fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.char_to_utf16(r.start)..self.char_to_utf16(r.end)
    }

    /// Screen x of a buffer position, if its line is in the last layout.
    /// Screen x of an offset and the index of the screen row it is on, if that row is laid out.
    fn x_for_offset(&self, offset: usize) -> Option<(Pixels, usize)> {
        let l = self.layout.as_ref()?;
        let (line, col) = self.buffer.line_col(offset);
        let (i, row) = l.rows.iter().enumerate().find(|(_, r)| r.holds(line, col))?;
        Some((l.text_left + row.x(col), l.first_row + i))
    }
}

/// Things the editor asks its host window to do.
pub enum EditorEvent {
    /// Right-click at this window position.
    ContextMenu(Point<Pixels>),
    /// The text (or the file it belongs to) changed; language servers need the new version.
    TextChanged,
    /// The file was written to disk.
    Saved,
    /// ⌘-click at this char offset: go to the definition there, or add a cursor if there is no language server.
    CmdClick(usize),
    /// Clicked into: with split panes, this becomes the active editor.
    Focused,
    /// Ask the language server for completions; answer with `show_completions` and this number.
    CompletionWanted(u64),
    /// Ask the language server to document the symbol at this offset (`show_hover`).
    HoverWanted(usize),
}

impl gpui::EventEmitter<EditorEvent> for EditorView {}

impl Focusable for EditorView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for EditorView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let r = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&r));
        Some(self.buffer.slice(r.start, r.end))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let s = *self.buffer.selections().last()?;
        Some(UTF16Selection {
            range: self.range_to_utf16(&(s.start()..s.end())),
            reversed: s.head < s.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16.map(|r| self.range_from_utf16(&r)).or_else(|| self.marked.clone());
        if let Some(r) = range {
            self.buffer.set_selections(vec![Selection::new(r.start, r.end)]);
        }
        let text = text.to_owned();
        let mut chars = text.chars();
        let single = chars.next().filter(|_| chars.next().is_none());
        match single {
            // Typing one character at a time (not IME, not paste): auto-close brackets and quotes.
            Some(c) if self.show_gutter && self.marked.is_none() => {
                self.edit(|b| {
                    if !b.type_char(c) {
                        b.insert(&text);
                    }
                }, cx);
                self.completion_after_typing(c, cx);
            }
            _ => self.edit(|b| b.insert(&text), cx),
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        new_selected_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .map(|r| self.range_from_utf16(&r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| {
                let s = self.buffer.selections().last().copied().unwrap_or(Selection::cursor(0));
                s.start()..s.end()
            });
        self.buffer.set_selections(vec![Selection::new(range.start, range.end)]);
        let owned = text.to_owned();
        self.edit(|b| b.insert(&owned), cx);
        let n = text.chars().count();
        self.marked = (n > 0).then_some(range.start..range.start + n);
        if let Some(sel) = new_selected_utf16 {
            // Selection is relative to the inserted text.
            let base = self.char_to_utf16(range.start);
            let r = self.range_from_utf16(&(base + sel.start..base + sel.end));
            self.buffer.set_selections(vec![Selection::new(r.start, r.end)]);
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let r = self.range_from_utf16(&range_utf16);
        let (x0, line) = self.x_for_offset(r.start)?;
        let (x1, _) = self.x_for_offset(r.end).unwrap_or((x0, line));
        let l = self.layout.as_ref()?;
        let y = l.bounds.top() + px(line as f32 * fonts::line_height() - self.scroll_y);
        let _ = element_bounds;
        Some(Bounds::new(point(x0, y), size((x1 - x0).max(px(2.)), px(fonts::line_height()))))
    }

    fn character_index_for_point(
        &mut self,
        pos: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let off = self.offset_for_point(pos)?;
        Some(self.char_to_utf16(off))
    }
}

impl Render for EditorView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        macro_rules! mv {
            ($action:ty, $motion:expr, $extend:expr) => {
                cx.listener(|this: &mut Self, _: &$action, _: &mut Window, cx: &mut Context<Self>| {
                    this.do_move($motion, $extend, cx)
                })
            };
        }
        let editor = div()
            .id("editor")
            .key_context("Editor")
            .track_focus(&self.focus_handle)
            .size_full()
            .cursor(CursorStyle::IBeam)
            .on_action(mv!(MoveLeft, Motion::Left, false))
            .on_action(mv!(MoveRight, Motion::Right, false))
            .on_action(mv!(MoveUp, Motion::Up(1), false))
            .on_action(mv!(MoveDown, Motion::Down(1), false))
            .on_action(mv!(SelectLeft, Motion::Left, true))
            .on_action(mv!(SelectRight, Motion::Right, true))
            .on_action(mv!(SelectUp, Motion::Up(1), true))
            .on_action(mv!(SelectDown, Motion::Down(1), true))
            .on_action(mv!(WordLeft, Motion::WordLeft, false))
            .on_action(mv!(WordRight, Motion::WordRight, false))
            .on_action(mv!(SelectWordLeft, Motion::WordLeft, true))
            .on_action(mv!(SelectWordRight, Motion::WordRight, true))
            .on_action(mv!(LineStart, Motion::LineStart, false))
            .on_action(mv!(LineEnd, Motion::LineEnd, false))
            .on_action(mv!(SelectLineStart, Motion::LineStart, true))
            .on_action(mv!(SelectLineEnd, Motion::LineEnd, true))
            .on_action(mv!(DocStart, Motion::DocStart, false))
            .on_action(mv!(DocEnd, Motion::DocEnd, false))
            .on_action(mv!(SelectDocStart, Motion::DocStart, true))
            .on_action(mv!(SelectDocEnd, Motion::DocEnd, true))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                let n = this.page_lines();
                this.do_move(Motion::Up(n), false, cx)
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                let n = this.page_lines();
                this.do_move(Motion::Down(n), false, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| {
                let n = this.page_lines();
                this.do_move(Motion::Up(n), true, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| {
                let n = this.page_lines();
                this.do_move(Motion::Down(n), true, cx)
            }))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.edit(|b| b.delete_backward(), cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.edit(|b| b.delete_forward(), cx)))
            .on_action(cx.listener(|this, _: &DeleteWordBackward, _, cx| {
                this.edit(|b| b.delete_word_backward(), cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleFold, _, cx| this.toggle_fold(cx)))
            .on_action(cx.listener(|this, _: &UnfoldAll, _, cx| this.unfold_all(cx)))
            .on_action(cx.listener(|this, _: &TriggerCompletion, _, cx| this.want_completions(cx)))
            .on_action(cx.listener(|this, _: &ShowHover, _, cx| {
                let at = this.buffer.selections().last().map_or(0, |s| s.head);
                cx.emit(EditorEvent::HoverWanted(at));
            }))
            .on_action(cx.listener(|this, _: &EditorEscape, _, cx| {
                if this.close_popups(cx) {
                    return;
                }
                // Otherwise Escape drops extra cursors.
                if this.buffer.selections().len() > 1 {
                    let head = this.buffer.selections().last().map_or(0, |s| s.head);
                    this.buffer.set_cursor(head);
                    this.touched(cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &Newline, _, cx| {
                if this.completion.is_some() {
                    return this.accept_completion(cx);
                }
                // Python and YAML open a block after a trailing colon.
                let colon = matches!(this.syntax_name.as_str(), "Python" | "YAML");
                if this.show_gutter {
                    this.edit(|b| b.insert_newline_auto(colon), cx)
                } else {
                    this.edit(|b| b.insert_newline(), cx)
                }
            }))
            .on_action(cx.listener(|this, _: &Tab, _, cx| {
                if this.completion.is_some() {
                    return this.accept_completion(cx);
                }
                // Tab with several lines selected indents them; otherwise it types a tab stop.
                if this.buffer.selection_spans_lines() {
                    this.edit(|b| { let n = b.indent().width(); b.indent_lines(n) }, cx)
                } else {
                    this.edit(|b| { let n = b.indent().width(); b.insert_tab(n) }, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &IndentLines, _, cx| this.edit(|b| { let n = b.indent().width(); b.indent_lines(n) }, cx)))
            .on_action(cx.listener(|this, _: &OutdentLines, _, cx| this.edit(|b| { let n = b.indent().width(); b.outdent_lines(n) }, cx)))
            .on_action(cx.listener(|this, _: &DuplicateLine, _, cx| this.edit(|b| b.duplicate_line(), cx)))
            .on_action(cx.listener(|this, _: &DeleteLine, _, cx| this.edit(|b| b.delete_line(), cx)))
            .on_action(cx.listener(|this, _: &MoveLineUp, _, cx| this.edit(|b| b.move_lines(true), cx)))
            .on_action(cx.listener(|this, _: &MoveLineDown, _, cx| this.edit(|b| b.move_lines(false), cx)))
            .on_action(cx.listener(|this, _: &JoinLines, _, cx| this.edit(|b| b.join_lines(), cx)))
            .on_action(cx.listener(|this, _: &InsertLineAfter, _, cx| this.edit(|b| b.insert_line_after(), cx)))
            .on_action(cx.listener(|this, _: &InsertLineBefore, _, cx| this.edit(|b| b.insert_line_before(), cx)))
            .on_action(cx.listener(|this, _: &ToggleComment, _, cx| {
                let token = comment_token(&this.syntax_name);
                this.edit(|b| b.toggle_comment(token), cx)
            }))
            .on_action(cx.listener(|this, _: &SelectLine, _, cx| {
                this.buffer.select_line();
                this.touched(cx);
            }))
            .on_action(cx.listener(|this, _: &AddNextOccurrence, _, cx| {
                this.buffer.add_next_occurrence();
                this.touched(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAllOccurrences, _, cx| {
                this.buffer.select_all_occurrences();
                this.touched(cx);
            }))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(false, window, cx)))
            .on_action(cx.listener(|this, _: &FindReplace, window, cx| this.open_find(true, window, cx)))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.find_step(true, cx)))
            .on_action(cx.listener(|this, _: &FindPrev, _, cx| this.find_step(false, cx)))
            .on_action(cx.listener(|this, _: &UseSelectionForFind, _, cx| this.use_selection_for_find(cx)))
            .on_action(cx.listener(|this, _: &Undo, _, cx| {
                this.marked = None;
                if this.buffer.undo() {
                    this.after_edit(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Redo, _, cx| {
                this.marked = None;
                if this.buffer.redo() {
                    this.after_edit(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.buffer.select_all();
                cx.notify();
            }))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_click))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .child(EditorElement { editor: cx.entity() });
        // The find bar floats over the editor but is *not* inside its key context, so the
        // editor's shortcuts (arrows, Enter, ...) don't fire while typing in the bar.
        let thumb = self.scrollbar().map(|(_, _, at, h, _)| {
            let active = self.scroll_drag.is_some();
            div()
                .absolute()
                .top(px(at))
                .right(px(2.))
                .w(px(if active { SCROLLBAR_W - 2.0 } else { 6.0 }))
                .h(px(h))
                .rounded(px(3.))
                .bg(rgba(if active { 0x9a9a9a99 } else { 0x80808055 }))
        });
        div()
            .size_full()
            .relative()
            .child(editor)
            .children(thumb)
            .children(self.render_popup())
            .children(self.find_bar.clone().map(|bar| div().absolute().top(px(8.)).right(px(18.)).child(bar)))
    }
}

// ---- the painting element -------------------------------------------------------------

struct EditorElement {
    editor: Entity<EditorView>,
}

/// What the overview strip draws: per row (start column, width in columns), and the box marking the
/// part in view as (y, height).
struct Minimap {
    lines: Vec<(u16, u16)>,
    view: (f32, f32),
}

/// The first row the strip shows: it scrolls in proportion, so the view box stays on it.
fn minimap_first(rows: usize, height: f32, top_row: f32) -> usize {
    let fit = (height / MINIMAP_LINE) as usize;
    if rows <= fit {
        return 0;
    }
    let progress = (top_row / (rows.saturating_sub(1).max(1)) as f32).clamp(0.0, 1.0);
    ((rows - fit) as f32 * progress) as usize
}

/// A row's text as a bar: where it starts and how long it is, in columns (capped to the strip).
fn minimap_bar(line: &str, start: usize, end: usize) -> (u16, u16) {
    let cap = (MINIMAP_W / MINIMAP_COL) as usize;
    let (mut col, mut from, mut to) = (0, None, 0);
    for c in line.chars().skip(start).take(end.saturating_sub(start).min(cap)) {
        let w = if c == '\t' { TAB_SIZE } else { 1 };
        if !c.is_whitespace() {
            from.get_or_insert(col);
            to = col + w;
        }
        col += w;
    }
    let from = from.unwrap_or(0).min(cap);
    (from as u16, (to.min(cap).saturating_sub(from)) as u16)
}

struct Frame {
    minimap: Option<Minimap>,
    gutter_w: f32,
    cell_w: f32,
    scroll_x: f32,
    scroll_y: f32,
    first_row: usize,
    rows: Vec<Row>,
    /// Line numbers: (row index within `rows`, shaped number).
    numbers: Vec<(usize, ShapedLine)>,
    /// Rows that are the header of a folded block.
    folded: Vec<usize>,
    current_lines: Vec<usize>,
    /// Changed lines in view, for the gutter: (line, kind).
    marks: Vec<(usize, ChangeKind)>,
    /// Find matches in view: (line, start col, end col).
    matches: Vec<(usize, usize, usize)>,
    focused: bool,
}

impl IntoElement for EditorElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

impl gpui::Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = Frame;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Frame {
        let started = Instant::now();
        let font_size = px(fonts::editor_size());
        let base_font = font(false, false);
        let font_id = window.text_system().resolve_font(&base_font);
        let cell_w = window.text_system().em_advance(font_id, font_size).map_or(7.8, f32::from);
        let focused = self.editor.read(cx).focus_handle.is_focused(window);
        let height = f32::from(bounds.size.height);

        self.editor.update(cx, |ed, _| {
            let n_lines = ed.buffer.len_lines();
            let digits = n_lines.to_string().len().max(3);
            let gutter_w = if ed.show_gutter {
                GUTTER_PAD_LEFT + digits as f32 * cell_w + GUTTER_PAD_RIGHT
            } else {
                8.0
            };
            let strip = if ed.minimap && ed.show_gutter { MINIMAP_W + SCROLLBAR_W } else { 0.0 };
            let text_w = (f32::from(bounds.size.width) - gutter_w - strip).max(cell_w * 8.0);
            let cols = ((text_w / cell_w) as usize).saturating_sub(2).max(8);
            if cols != ed.wrap_cols {
                ed.wrap_cols = cols;
                ed.map_stale |= ed.wrap;
            }
            ed.refresh_map();

            // 1) vertical scroll: reveal the caret if an edit/motion asked for it.
            if ed.reveal_cursor {
                if let Some(head) = ed.buffer.selections().last().map(|s| s.head) {
                    let (line, col) = ed.buffer.line_col(head);
                    ed.unfold_to(line);
                    let y = ed.map.row_of(line, col) as f32 * fonts::line_height();
                    let margin = SCROLL_MARGIN_LINES * fonts::line_height();
                    if y < ed.scroll_y + margin {
                        ed.scroll_y = y - margin;
                    } else if y + fonts::line_height() > ed.scroll_y + height - margin {
                        ed.scroll_y = y + fonts::line_height() - height + margin;
                    }
                    // A very long line only lays out what is in view: bring the caret's column there first.
                    if !ed.wrap && ed.buffer.line_len(line) > LONG_LINE {
                        let x = col as f32 * cell_w;
                        if x < ed.scroll_x || x > ed.scroll_x + text_w - 4.0 * cell_w {
                            ed.scroll_x = (x - text_w / 2.0).max(0.0);
                        }
                    }
                }
            }
            ed.clamp_scroll();

            // 2) shape the visible rows.
            let first_row = (ed.scroll_y / fonts::line_height()).floor() as usize;
            let count = ((height / fonts::line_height()).ceil() as usize + 1).min(ed.map.len().saturating_sub(first_row));
            let segs: Vec<display::Seg> = (first_row..first_row + count).map(|i| ed.map.seg(i)).collect();
            // Highlight each run of neighbouring lines (a fold can put thousands of lines between two rows).
            let mut run: Option<(usize, usize)> = None;
            for seg in &segs {
                match run {
                    Some((from, to)) if seg.line <= to + 1 => run = Some((from, seg.line)),
                    Some((from, to)) => {
                        ed.ensure_spans(from, to + 1 - from);
                        run = Some((seg.line, seg.line));
                    }
                    None => run = Some((seg.line, seg.line)),
                }
            }
            if let Some((from, to)) = run {
                ed.ensure_spans(from, to + 1 - from);
            }
            let first_line = segs.first().map_or(0, |s| s.line);
            let end_line = segs.last().map_or(0, |s| s.line + 1);

            let base = ed.theme.base_style();
            let mut rows: Vec<Row> = Vec::with_capacity(count);
            let marks = diagnostic_marks(&ed.diagnostics, first_line, end_line);
            let mut full: Option<(usize, String)> = None;
            for seg in &segs {
                if full.as_ref().is_none_or(|f| f.0 != seg.line) {
                    full = Some((seg.line, ed.buffer.line(seg.line)));
                }
                let text = &full.as_ref().expect("just set").1;
                let chars = text.chars().count();
                let (from, to, x0) = if !ed.wrap && chars > LONG_LINE {
                    let from = ((ed.scroll_x / cell_w) as usize).saturating_sub(100).min(chars);
                    (from, (from + cols + 300).min(chars), from as f32 * cell_w)
                } else {
                    (seg.start.min(chars), seg.end.min(chars), 0.0)
                };
                let (b0, b1) = (byte_of_col(text, from), byte_of_col(text, to));
                let line = text[b0..b1].to_owned();
                let exp = Expanded::new(&line);
                let spans: Vec<Span> = ed
                    .line_spans
                    .get(&seg.line)
                    .or_else(|| ed.approx_spans.get(&seg.line))
                    .map(|all| {
                        all.iter()
                            .filter(|sp| sp.end > b0 && sp.start < b1)
                            .map(|sp| Span { start: sp.start.max(b0) - b0, end: sp.end.min(b1) - b0, style: sp.style })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut runs = build_runs(&exp, &spans, &ed.theme, base.fg);
                if let Some(on_line) = marks.get(&seg.line) {
                    runs = apply_underlines(runs, &squiggle_in(text, &exp, from, to, on_line));
                }
                let shaped = window.text_system().shape_line(SharedString::from(exp.text.clone()), font_size, &runs, None);
                rows.push(Row {
                    shaped,
                    exp,
                    line,
                    no: seg.line,
                    col0: from,
                    x0: px(x0),
                    first: seg.start == 0,
                    last: seg.end == usize::MAX,
                });
            }
            let current_lines: Vec<usize> =
                ed.buffer.selections().iter().map(|s| ed.buffer.line_col(s.head).0).collect();
            let mut numbers = Vec::with_capacity(count);
            for (i, row) in rows.iter().enumerate().filter(|(_, r)| ed.show_gutter && r.first) {
                let text = (row.no + 1).to_string();
                let is_current = current_lines.contains(&row.no);
                let color = hsla(if is_current { ed.theme.foreground } else { ed.theme.gutter_foreground });
                let run = TextRun {
                    len: text.len(),
                    font: font(is_current, false),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                numbers.push((i, window.text_system().shape_line(text.into(), font_size, &[run], None)));
            }
            let folded: Vec<usize> = rows.iter().enumerate().filter(|(_, r)| r.last && ed.folds.contains(&r.no)).map(|(i, _)| i).collect();

            // 3) horizontal scroll: reveal the caret column.
            if ed.reveal_cursor {
                if let Some(head) = ed.buffer.selections().last().map(|s| s.head) {
                    let (line, col) = ed.buffer.line_col(head);
                    if let Some(row) = rows.iter().find(|r| r.holds(line, col)) {
                        let x = f32::from(row.x(col));
                        let pad = 4.0 * cell_w;
                        if ed.wrap {
                            ed.scroll_x = 0.0;
                        } else if x < ed.scroll_x + pad {
                            ed.scroll_x = (x - pad).max(0.0);
                        } else if x > ed.scroll_x + text_w - pad {
                            ed.scroll_x = x - text_w + pad;
                        }
                    }
                }
                ed.reveal_cursor = false;
            }
            ed.clamp_scroll();

            let text_left = bounds.left() + px(gutter_w - ed.scroll_x);
            // Reborrow-free: store the layout used by mouse handling.
            ed.layout = Some(Layout { bounds, text_left, first_row, rows: rows.clone() });

            let marks: Vec<(usize, ChangeKind)> = if ed.show_gutter {
                ed.changes
                    .iter()
                    .filter(|c| c.new.end >= first_line && c.new.start <= end_line)
                    .flat_map(|c| {
                        let kind = c.kind();
                        if kind == ChangeKind::Deleted { vec![(c.new.start, kind)] } else { c.new.clone().map(|l| (l, kind)).collect() }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            // Find matches intersecting the visible lines.
            let (lo, hi) = (ed.buffer.line_start(first_line), ed.buffer.line_start(end_line));
            let a = ed.find_matches.partition_point(|r| r.end <= lo);
            let b = ed.find_matches.partition_point(|r| r.start < hi);
            let matches: Vec<(usize, usize, usize)> = ed.find_matches[a..b.max(a)]
                .iter()
                .map(|r| {
                    let (line, col) = ed.buffer.line_col(r.start);
                    (line, col, col + (r.end - r.start))
                })
                .collect();

            let minimap = (strip > 0.0).then(|| {
                let top_row = ed.scroll_y / fonts::line_height();
                let first = minimap_first(ed.map.len(), height, top_row);
                let shown = ((height / MINIMAP_LINE).ceil() as usize).min(ed.map.len() - first);
                let lines = (first..first + shown)
                    .map(|i| {
                        let seg = ed.map.seg(i);
                        ed.buffer.with_line(seg.line, |l| minimap_bar(l, seg.start, seg.end))
                    })
                    .collect();
                Minimap { lines, view: ((top_row - first as f32) * MINIMAP_LINE, height / fonts::line_height() * MINIMAP_LINE) }
            });

            perf::note_prepaint(started);
            Frame {
                minimap,
                gutter_w,
                cell_w,
                scroll_x: ed.scroll_x,
                scroll_y: ed.scroll_y,
                first_row,
                rows,
                numbers,
                folded,
                current_lines,
                marks,
                matches,
                focused,
            }
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        frame: &mut Frame,
        window: &mut Window,
        cx: &mut App,
    ) {
        let started = Instant::now();
        let focus = self.editor.read(cx).focus_handle.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.editor.clone()), cx);

        // Everything needed from the editor is copied out first, so no borrow of
        // `cx` is held while painting.
        struct SelPos {
            start: (usize, usize),
            end: (usize, usize),
            head: (usize, usize),
            empty: bool,
        }
        let (theme, sels) = {
            let ed = self.editor.read(cx);
            let b = &ed.buffer;
            let sels: Vec<SelPos> = b
                .selections()
                .iter()
                .map(|s| SelPos {
                    start: b.line_col(s.start()),
                    end: b.line_col(s.end()),
                    head: b.line_col(s.head),
                    empty: s.is_empty(),
                })
                .collect();
            (ed.theme.clone(), sels)
        };
        let top = bounds.top();
        let scroll_y = frame.scroll_y;
        let first_row = frame.first_row;
        // Y of the i-th laid out row.
        let y_of = |i: usize| top + px((first_row + i) as f32 * fonts::line_height() - scroll_y);
        let text_left = bounds.left() + px(frame.gutter_w - frame.scroll_x);
        let lh = px(fonts::line_height());
        let rows = &frame.rows;

        // Background.
        window.paint_quad(fill(bounds, hsla(theme.background)));

        // Current-line highlight (only for caret lines without a selection).
        for s in sels.iter().filter(|s| s.empty) {
            for (i, _) in rows.iter().enumerate().filter(|(_, r)| r.holds(s.head.0, s.head.1)) {
                window.paint_quad(fill(
                    Bounds::new(point(bounds.left(), y_of(i)), size(bounds.size.width, lh)),
                    hsla(theme.line_highlight),
                ));
            }
        }

        let text_bounds = Bounds::new(
            point(bounds.left() + px(frame.gutter_w), bounds.top()),
            size(bounds.size.width - px(frame.gutter_w), bounds.size.height),
        );
        let cell_w = frame.cell_w;
        let focused = frame.focused;
        window.with_content_mask(Some(ContentMask { bounds: text_bounds }), |window| {
            // Find matches sit under the selection.
            let match_color = hsla(Rgb::hex(FIND_MATCH_BG));
            for &(line, c0, c1) in &frame.matches {
                for (i, row) in rows.iter().enumerate().filter(|(_, r)| r.no == line) {
                    let (from, to) = (c0.max(row.col0), c1.min(row.end_col()));
                    if from < to {
                        let (x0, x1) = (row.x(from), row.x(to));
                        window.paint_quad(fill(
                            Bounds::new(point(text_left + x0, y_of(i)), size((x1 - x0).max(px(2.)), lh)),
                            match_color,
                        ));
                    }
                }
            }

            // Selections.
            let sel_color = hsla(theme.selection);
            for s in sels.iter().filter(|s| !s.empty) {
                let ((l0, c0), (l1, c1)) = (s.start, s.end);
                for (i, row) in rows.iter().enumerate().filter(|(_, r)| (l0..=l1).contains(&r.no)) {
                    let from = if row.no == l0 { c0.max(row.col0) } else { row.col0 };
                    let ends_here = row.no == l1 && c1 <= row.end_col();
                    let to = if row.no == l1 { c1.min(row.end_col()) } else { row.end_col() };
                    // A selected line break shows as one extra cell.
                    let pad = if !ends_here && row.no < l1 && row.last { cell_w } else { 0.0 };
                    if from > to || (from == to && pad == 0.0) {
                        continue;
                    }
                    let (x0, x1) = (row.x(from), row.x(to) + px(pad));
                    window.paint_quad(fill(
                        Bounds::new(point(text_left + x0, y_of(i)), size((x1 - x0).max(px(0.)), lh)),
                        sel_color,
                    ));
                }
            }

            // Text.
            for (i, row) in rows.iter().enumerate() {
                let _ = row.shaped.paint(point(text_left + row.x0, y_of(i)), lh, window, cx);
            }
            // A folded block shows as a mark after its first line.
            for &i in &frame.folded {
                let row = &rows[i];
                let x = text_left + row.x(row.end_col()) + px(cell_w);
                window.paint_quad(fill(Bounds::new(point(x, y_of(i) + px(3.)), size(px(cell_w * 3.0), lh - px(6.))), hsla(theme.selection)));
                for dot in 0..3 {
                    let at = point(x + px(cell_w * (0.5 + dot as f32) - 1.0), y_of(i) + lh / 2.0 - px(1.));
                    window.paint_quad(fill(Bounds::new(at, size(px(2.), px(2.))), hsla(theme.foreground)));
                }
            }

            // Carets.
            if focused {
                let caret = hsla(theme.caret);
                for s in &sels {
                    let (line, col) = s.head;
                    let Some((i, row)) = rows.iter().enumerate().find(|(_, r)| r.holds(line, col)) else { continue };
                    window.paint_quad(fill(Bounds::new(point(text_left + row.x(col), y_of(i)), size(px(2.), lh)), caret));
                }
            }
        });

        // Gutter (drawn last so scrolled text never shows through).
        window.paint_quad(fill(
            Bounds::new(bounds.origin, size(px(frame.gutter_w), bounds.size.height)),
            hsla(theme.background),
        ));
        for (i, num) in &frame.numbers {
            let x = bounds.left() + px(frame.gutter_w - GUTTER_PAD_RIGHT) - num.width;
            if frame.current_lines.contains(&rows[*i].no) {
                window.paint_quad(fill(
                    Bounds::new(point(bounds.left(), y_of(*i)), size(px(frame.gutter_w), lh)),
                    hsla(theme.line_highlight),
                ));
            }
            let _ = num.paint(point(x, y_of(*i)), lh, window, cx);
        }
        // Change markers on the gutter's left edge: green added, blue modified, red deleted.
        for (line, kind) in &frame.marks {
            let (color, w, h, dy) = match kind {
                ChangeKind::Added => (0x2ea043, 3.0, lh, px(0.)),
                ChangeKind::Modified => (0x3b82f6, 3.0, lh, px(0.)),
                ChangeKind::Deleted => (0xf85149, 7.0, px(2.), px(-1.)),
            };
            for (i, _) in rows.iter().enumerate().filter(|(_, r)| r.no == *line) {
                window.paint_quad(fill(
                    Bounds::new(point(bounds.left() + px(1.), y_of(i) + dy), size(px(w), h)),
                    hsla(Rgb::hex(color)),
                ));
            }
        }

        if let Some(map) = &frame.minimap {
            let left = bounds.right() - px(SCROLLBAR_W + MINIMAP_W);
            window.paint_quad(fill(Bounds::new(point(left, bounds.top()), size(px(MINIMAP_W + SCROLLBAR_W), bounds.size.height)), hsla(theme.background)));
            window.paint_quad(fill(Bounds::new(point(left, bounds.top() + px(map.view.0)), size(px(MINIMAP_W), px(map.view.1.max(6.0)))), hsla(theme.line_highlight)));
            let mut ink = hsla(theme.foreground);
            ink.a = 0.45;
            for (i, &(from, width)) in map.lines.iter().enumerate().filter(|(_, l)| l.1 > 0) {
                window.paint_quad(fill(
                    Bounds::new(
                        point(left + px(4.0 + from as f32 * MINIMAP_COL), bounds.top() + px(i as f32 * MINIMAP_LINE)),
                        size(px((width as f32 * MINIMAP_COL).min(MINIMAP_W - 6.0 - from as f32 * MINIMAP_COL).max(1.0)), px(MINIMAP_LINE - 1.0)),
                    ),
                    ink,
                ));
            }
        }

        perf::note_paint(started, self.editor.read(cx).last_input);
        self.editor.update(cx, |ed, _| ed.last_input = None);
    }
}

// ---- diagnostics underlines --------------------------------------------------------

/// Where a diagnostic touches one line: UTF-16 columns, `u32::MAX` meaning "to the end of the line".
type LineMark = (u32, u32, Severity);

/// The diagnostics that touch lines `first..last`, split per line.
fn diagnostic_marks(diagnostics: &[Diagnostic], first: usize, last: usize) -> std::collections::HashMap<usize, Vec<LineMark>> {
    let mut by_line: std::collections::HashMap<usize, Vec<LineMark>> = std::collections::HashMap::new();
    for d in diagnostics {
        let (s, e) = (d.range.start, d.range.end);
        if (e.line as usize) < first || (s.line as usize) >= last {
            continue;
        }
        for l in (s.line as usize).max(first)..=(e.line as usize).min(last.saturating_sub(1)) {
            let from = if l == s.line as usize { s.character } else { 0 };
            let to = if l == e.line as usize { e.character } else { u32::MAX };
            by_line.entry(l).or_default().push((from, to, d.severity));
        }
    }
    // Least severe first, so a more severe mark painted later wins where they overlap.
    for v in by_line.values_mut() {
        v.sort_by_key(|m| std::cmp::Reverse(m.2));
    }
    by_line
}

fn severity_color(s: Severity) -> Hsla {
    gpui::rgb(match s {
        Severity::Error => 0xf14c4c,
        Severity::Warning => 0xd7a72b,
        Severity::Info => 0x4c9be8,
        Severity::Hint => 0x8a8f98,
    })
    .into()
}

/// Display-byte ranges (in the tab-expanded line) to underline, with their colors.
#[cfg(test)]
fn squiggle_ranges(line: &str, exp: &Expanded, marks: &[LineMark]) -> Vec<(usize, usize, Hsla)> {
    squiggle_in(line, exp, 0, usize::MAX, marks)
}

/// [`squiggle_ranges`] for a row showing chars `start..end` of `line`; `exp` is that piece expanded.
fn squiggle_in(line: &str, exp: &Expanded, start: usize, end: usize, marks: &[LineMark]) -> Vec<(usize, usize, Hsla)> {
    let chars = line.chars().count();
    if chars == 0 {
        return Vec::new();
    }
    let end = end.min(chars);
    let piece = &line[byte_of_col(line, start)..byte_of_col(line, end)];
    marks
        .iter()
        .filter_map(|&(from, to, sev)| {
            let mut a = lsp_pos::utf16_to_char(line, from as usize).min(chars - 1);
            let mut b = if to == u32::MAX { chars } else { lsp_pos::utf16_to_char(line, to as usize).min(chars) };
            if b <= a {
                // An empty range (a caret position): underline the character it sits on.
                b = (a + 1).min(chars);
                a = b - 1;
            }
            let (a, b) = (a.max(start), b.min(end));
            (a < b).then(|| (exp.display_of(byte_of_col(piece, a - start)), exp.display_of(byte_of_col(piece, b - start)), severity_color(sev)))
        })
        .collect()
}

/// Give the parts of `runs` covered by `marks` a wavy underline. Later marks win where they overlap.
fn apply_underlines(runs: Vec<TextRun>, marks: &[(usize, usize, Hsla)]) -> Vec<TextRun> {
    if marks.is_empty() {
        return runs;
    }
    let mut cuts: Vec<usize> = marks.iter().flat_map(|m| [m.0, m.1]).collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::with_capacity(runs.len() + cuts.len());
    let mut pos = 0;
    for run in runs {
        let end = pos + run.len;
        let mut start = pos;
        let mut points: Vec<usize> = cuts.iter().copied().filter(|&c| c > start && c < end).collect();
        points.push(end);
        for stop in points {
            let covering = marks.iter().rev().find(|m| m.0 <= start && start < m.1);
            let mut piece = run.clone();
            piece.len = stop - start;
            if let Some(&(_, _, color)) = covering {
                piece.underline = Some(UnderlineStyle { color: Some(color), thickness: px(1.), wavy: true });
            }
            out.push(piece);
            start = stop;
        }
        pos = end;
    }
    out
}

fn build_runs(exp: &Expanded, spans: &[Span], theme: &Theme, base_fg: Rgb) -> Vec<TextRun> {
    let total = exp.text.len();
    let mk = |len: usize, fg: Rgb, bold: bool, italic: bool, underline: bool| TextRun {
        len,
        font: font(bold, italic),
        color: hsla(fg),
        background_color: None,
        underline: underline.then(|| UnderlineStyle {
            color: Some(hsla(fg)),
            thickness: px(1.),
            wavy: false,
        }),
        strikethrough: None,
    };
    let _ = theme;
    let mut runs = Vec::with_capacity(spans.len() + 1);
    let mut pos = 0;
    for sp in spans {
        let (s, e) = (exp.display_of(sp.start), exp.display_of(sp.end));
        if s > pos {
            runs.push(mk(s - pos, base_fg, false, false, false));
        }
        if e > s.max(pos) {
            let st = sp.style;
            runs.push(mk(e - s.max(pos), st.fg, st.bold, st.italic, st.underline));
            pos = e;
        }
    }
    if pos < total {
        runs.push(mk(total - pos, base_fg, false, false, false));
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use mide_syntax::Style;

    fn total(runs: &[TextRun]) -> usize {
        runs.iter().map(|r| r.len).sum()
    }

    #[test]
    fn tabs_expand_to_stops_and_map_back() {
        let e = Expanded::new("\tab\tc");
        assert_eq!(e.text, "    ab  c"); // tab -> 4, then 'a','b' (col 6), tab -> 2
        assert_eq!(e.display_of(0), 0);
        assert_eq!(e.display_of(1), 4); // after the first tab
        assert_eq!(e.display_of(4), 8); // after the second tab
        assert_eq!(e.display_of(5), 9); // end of line
        // Clicking inside the first tab snaps to the nearer side.
        assert_eq!(e.orig_for_display(1, 5), 0);
        assert_eq!(e.orig_for_display(3, 5), 1);
        assert_eq!(e.orig_for_display(9, 5), 5); // past the end
    }

    #[test]
    fn multibyte_chars_map_on_char_boundaries() {
        let line = "é→x"; // 2-byte, 3-byte, 1-byte
        let e = Expanded::new(line);
        assert_eq!(e.text, line);
        assert_eq!(e.display_of(0), 0);
        assert_eq!(e.display_of(2), 2);
        assert_eq!(e.display_of(5), 5);
        assert_eq!(e.orig_for_display(2, line.len()), 2);
        assert_eq!(byte_of_col(line, 2), 5);
        assert_eq!(byte_of_col(line, 99), line.len());
    }

    #[test]
    fn runs_tile_the_display_text_exactly() {
        let theme = Theme::default_dark();
        let fg = theme.foreground;
        let st = |c| Style { fg: Rgb::hex(c), bold: false, italic: false, underline: false };
        let line = "\tkey: \"v\"";
        let e = Expanded::new(line);
        let spans = vec![
            Span { start: 0, end: 1, style: st(0x111111) },
            Span { start: 1, end: 4, style: st(0x222222) },
            // Gap at 4..6 must be filled with the base color.
            Span { start: 6, end: 9, style: st(0x333333) },
        ];
        let runs = build_runs(&e, &spans, &theme, fg);
        assert_eq!(total(&runs), e.text.len());
        assert!(runs.iter().all(|r| r.len > 0));
        // No spans at all: one base run; empty line: no runs.
        assert_eq!(build_runs(&e, &[], &theme, fg).len(), 1);
        assert!(build_runs(&Expanded::new(""), &[], &theme, fg).is_empty());
    }

    #[test]
    fn runs_tile_unicode_and_trailing_spans() {
        let theme = Theme::default_dark();
        let st = Style { fg: theme.foreground, bold: true, italic: true, underline: true };
        let line = "é→x";
        let e = Expanded::new(line);
        let runs = build_runs(&e, &[Span { start: 0, end: line.len(), style: st }], &theme, theme.foreground);
        assert_eq!(total(&runs), line.len());
        assert_eq!(runs.len(), 1);
        assert!(runs[0].underline.is_some());
    }

    #[test]
    fn comment_tokens_follow_the_language() {
        assert_eq!(comment_token("Rust"), "//");
        assert_eq!(comment_token("JavaScript"), "//");
        assert_eq!(comment_token("Python"), "#");
        assert_eq!(comment_token("YAML"), "#");
        assert_eq!(comment_token("TOML"), "#");
        assert_eq!(comment_token("Bourne Again Shell (bash)"), "#");
        assert_eq!(comment_token("Dockerfile"), "#");
        assert_eq!(comment_token("SQL"), "--");
        assert_eq!(comment_token("Lua"), "--");
        assert_eq!(comment_token("Plain Text"), "//");
        assert_eq!(comment_token("LaTeX"), "%");
        assert_eq!(comment_token("Markdown"), "//");
    }

    // ---- diagnostics underlines ----

    use mide_lsp::types::{Position as P, Range as R};

    fn run(len: usize) -> TextRun {
        TextRun { len, font: font(false, false), color: hsla(Rgb { r: 255, g: 255, b: 255 }), background_color: None, underline: None, strikethrough: None }
    }

    fn lens(runs: &[TextRun]) -> Vec<(usize, bool)> {
        runs.iter().map(|r| (r.len, r.underline.is_some())).collect()
    }

    #[test]
    fn underlines_split_runs_at_the_mark_edges_and_keep_the_total_length() {
        let red: Hsla = gpui::rgb(0xff0000).into();
        let out = apply_underlines(vec![run(5), run(5)], &[(3, 7, red)]);
        assert_eq!(lens(&out), [(3, false), (2, true), (2, true), (3, false)]);
        assert_eq!(out.iter().map(|r| r.len).sum::<usize>(), 10);
        assert!(out[1].underline.unwrap().wavy);
        // No marks: untouched.
        assert_eq!(lens(&apply_underlines(vec![run(4)], &[])), [(4, false)]);
        // A mark covering everything, and one that starts at 0.
        assert_eq!(lens(&apply_underlines(vec![run(4)], &[(0, 4, red)])), [(4, true)]);
        assert_eq!(lens(&apply_underlines(vec![run(4)], &[(0, 2, red)])), [(2, true), (2, false)]);
    }

    #[test]
    fn a_later_mark_wins_where_marks_overlap() {
        let (warn, err): (Hsla, Hsla) = (gpui::rgb(0xd7a72b).into(), gpui::rgb(0xf14c4c).into());
        let out = apply_underlines(vec![run(10)], &[(0, 8, warn), (4, 6, err)]);
        assert_eq!(lens(&out).iter().map(|x| x.0).collect::<Vec<_>>(), [4, 2, 2, 2]);
        assert_eq!(out[1].underline.unwrap().color, Some(err));
        assert_eq!(out[0].underline.unwrap().color, Some(warn));
        assert_eq!(out[2].underline.unwrap().color, Some(warn));
        assert!(out[3].underline.is_none());
    }

    fn diag(sl: u32, sc: u32, el: u32, ec: u32, severity: Severity) -> Diagnostic {
        Diagnostic { range: R { start: P { line: sl, character: sc }, end: P { line: el, character: ec } }, severity, message: "m".into(), source: None, code: None }
    }

    #[test]
    fn multi_line_diagnostics_are_split_per_line_and_least_severe_first() {
        let ds = [diag(1, 4, 3, 2, Severity::Warning), diag(2, 0, 2, 3, Severity::Error), diag(9, 0, 9, 1, Severity::Error)];
        let marks = diagnostic_marks(&ds, 0, 5);
        assert_eq!(marks[&1], [(4, u32::MAX, Severity::Warning)]);
        assert_eq!(marks[&2], [(0, u32::MAX, Severity::Warning), (0, 3, Severity::Error)], "the error is painted last, so it wins");
        assert_eq!(marks[&3], [(0, 2, Severity::Warning)]);
        assert!(!marks.contains_key(&9), "outside the visible lines");
        assert!(!marks.contains_key(&0));
    }

    #[test]
    fn squiggles_handle_tabs_wide_chars_and_empty_ranges() {
        let line = "\tlet 😀x = 1;";
        let exp = Expanded::new(line);
        // "x" is char column 6 (tab, l, e, t, space, emoji, x), UTF-16 column 7 because the emoji takes two units.
        let r = squiggle_ranges(line, &exp, &[(7, 8, Severity::Error)]);
        let x_start = exp.display_of(byte_of_col(line, 6));
        assert_eq!((r[0].0, r[0].1), (x_start, x_start + 1));
        // An empty range underlines the char it sits on; one at the very end falls back to the last char.
        let r = squiggle_ranges("ab", &Expanded::new("ab"), &[(1, 1, Severity::Hint), (9, 9, Severity::Hint)]);
        assert_eq!((r[0].0, r[0].1), (1, 2));
        assert_eq!((r[1].0, r[1].1), (1, 2));
        assert!(squiggle_ranges("", &Expanded::new(""), &[(0, 1, Severity::Error)]).is_empty());
    }

    #[test]
    fn the_overview_strip_follows_the_view() {
        assert_eq!(minimap_first(10, 300.0, 5.0), 0, "everything fits");
        assert_eq!(minimap_first(1000, 300.0, 0.0), 0);
        assert_eq!(minimap_first(1000, 300.0, 999.0), 900, "at the bottom the strip shows the end");
        assert_eq!(minimap_bar("    let x;  ", 0, usize::MAX), (4, 6));
        assert_eq!(minimap_bar("\tab", 0, usize::MAX), (4, 2));
        assert_eq!(minimap_bar("   ", 0, usize::MAX), (0, 0));
        assert_eq!(minimap_bar("abcdef", 2, 4), (0, 2), "one wrapped piece");
        assert!(minimap_bar(&"x".repeat(5000), 0, usize::MAX).1 as f32 * MINIMAP_COL <= MINIMAP_W);
    }
}
