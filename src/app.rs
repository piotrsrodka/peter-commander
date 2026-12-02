use std::env;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::widgets::ListState;

use crate::archive::{Archive, Background, Format};
use crate::bulk_rename::{self, Plan};
use crate::clipboard::Clipboard;
use crate::editor::{self, Command as EditorCommand, Editor};
use crate::fs_ops;
use crate::git_diff;
use crate::hex::{self, HexData, HexLayout};
use crate::image_preview::ImagePreview;
use crate::job::Job;
use crate::logging;
use crate::menu::{self, Action, MenuCategory};
use crate::pack::PackDialog;
use crate::pane::{Pane, SortKey};
use crate::preview;
use crate::state;
use crate::transfer::{self, Overwrite, TextField, Transfer};

/// What indexes an archive off the UI thread: `archive::index`, or in
/// tests something that holds it back until told.
pub type Indexer = Arc<dyn Fn(&Path, &AtomicBool) -> Result<Arc<Archive>> + Send + Sync>;

/// What an archive is being indexed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadFor {
    /// Enter: going into it.
    Enter,
    /// File > Extract: the Copy dialog for all of it.
    Extract,
}

/// An archive being indexed before PC can go into it (or extract it),
/// "Reading archive…" showing meanwhile.
pub struct ArchiveLoad {
    side: Side,
    load_for: LoadFor,
    /// The directory the pane was in, with the cursor on the archive.
    dir: PathBuf,
    pub path: PathBuf,
    /// `App::archive_generation` when it started.
    generation: u64,
    indexing: Background<Arc<Archive>>,
}

/// How long Enter waits for an archive's index before showing "Reading
/// archive…": a small one is there by then, and opens without a flash.
const INDEX_GRACE: Duration = Duration::from_millis(30);

/// How long a flash message (`App::flash`) stays on the screen.
pub const FLASH_FOR: Duration = Duration::from_secs(2);

/// `App::split` for two sides of equal width.
pub const EQUAL_SPLIT: u16 = 500;

/// What a click lands on in a dialog: one of its buttons (by position in
/// the button row, left to right), its text field, a choice of a radio row
/// (Pack's format, by position) or one side of a settings switch; in the
/// help and logs boxes, a page to turn to or the words that close them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogHit {
    Button(usize),
    Field,
    Choice(usize),
    Setting { row: usize, side: usize },
    Page(usize),
    Close,
}

/// Where a pane's list went in the last drawn frame, for clicks: the rows'
/// area, what each of its rows, top to bottom, puts the cursor on (`None`
/// for a group header or a note in the Changes view, and past the end), the
/// column headers with the sort each picks and the path in its title. Empty
/// for a pane showing the quick view or the editor instead.
#[derive(Debug, Clone, Default)]
pub struct PaneHits {
    pub rows: Rect,
    pub targets: Vec<Option<usize>>,
    pub headers: Vec<(Rect, SortKey)>,
    /// The path in the top border, where a click copies it.
    pub title: Rect,
}

impl PaneHits {
    /// What a click at `pos` lands on among the rows.
    pub fn row_at(&self, pos: ratatui::layout::Position) -> Option<usize> {
        if !self.rows.contains(pos) {
            return None;
        }
        self.targets
            .get(usize::from(pos.y - self.rows.y))
            .copied()
            .flatten()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    Delete,
    /// Delete, but to the desktop trash/recycle bin instead of for good —
    /// what F8 does while the "Move to trash" setting is on.
    Trash,
    /// Trash where the crate can only do it by *copying* into the home
    /// trash (see `fs_ops::trash_needs_copy`) — same operation, but the
    /// confirmation says so first.
    TrashByCopy,
    Copy,
    Move,
    /// File > Decompress: a whole archive unpacked beside it, into a
    /// directory named after it — or a single compressed file
    /// (`data.json.xz`) into the file it holds (see `Transfer::compressed`).
    Extract,
    /// File > Pack: a new archive beside what's packed.
    Pack,
}

impl DialogKind {
    pub fn verb(&self) -> &'static str {
        match self {
            DialogKind::Delete => "Delete",
            DialogKind::Trash | DialogKind::TrashByCopy => "Trash",
            DialogKind::Copy => "Copy",
            DialogKind::Move => "Move",
            DialogKind::Extract => "Decompress",
            DialogKind::Pack => "Compress",
        }
    }

    /// Delete and Move are destructive/hard to undo and default to "no";
    /// Copy is non-destructive and defaults to "yes".
    pub fn default_yes(&self) -> bool {
        matches!(
            self,
            DialogKind::Copy | DialogKind::Extract | DialogKind::Pack
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInputKind {
    MkDir,
    NewFile,
    SelectFiles,
    UnselectFiles,
    /// The editor's File > Save As (and a save whose file has gone).
    SaveAs,
    /// F5 in the quick view's hex view: an offset to go to.
    Goto,
    /// Ctrl+G in the editor or the quick view of text: a line to go to.
    GotoLine,
}

impl TextInputKind {
    pub fn title(&self) -> &'static str {
        match self {
            TextInputKind::MkDir => "New directory",
            TextInputKind::NewFile => "New file",
            TextInputKind::SelectFiles => "Select",
            TextInputKind::UnselectFiles => "Unselect",
            TextInputKind::SaveAs => "Save as",
            TextInputKind::Goto => "Goto",
            TextInputKind::GotoLine => "Go to line",
        }
    }

    pub fn prompt(&self) -> &'static str {
        match self {
            TextInputKind::MkDir => "New directory name:",
            TextInputKind::NewFile => "New file name:",
            TextInputKind::SelectFiles => "Select files matching (e.g. *.jpg *.png):",
            TextInputKind::UnselectFiles => "Unselect files matching (e.g. *.jpg *.png):",
            TextInputKind::SaveAs => "Save as (a name is next to the file):",
            TextInputKind::Goto => "Offset: 0x1A40, 1A40h, 6720 or 50%",
            TextInputKind::GotoLine => "Line number (or line:column in the editor):",
        }
    }
}

/// What F8 in the Changes view is about to do (or F2, staging a conflict
/// whose file still has its markers): to the row as it was when the key
/// was pressed, whatever the view (refreshed meanwhile) shows now.
#[derive(Debug, Clone)]
pub struct ChangeConfirm {
    pub action: git_diff::RowAction,
    pub row: git_diff::ChangeRow,
    /// The work tree's top, which the row's paths are from.
    pub root: PathBuf,
    /// How a file it deletes goes: to the trash, or for good (Shift+F8, or
    /// with the trash setting off).
    pub delete_kind: DialogKind,
    /// The row's file is on disk (a staged new file may be gone from it).
    pub on_disk: bool,
}

pub enum Dialog {
    None,
    Confirm {
        kind: DialogKind,
        /// `(display name, full source path)` for every item this confirms
        /// acting on — one entry for the common single-selection case, or
        /// every marked item when the active pane has tags.
        items: Vec<(String, PathBuf)>,
    },
    /// Copy/Move, with an editable target. Turns into the overwrite prompt
    /// when that target has items in the way, so nothing is replaced without
    /// being asked.
    Transfer(Transfer),
    /// Pack: the new archive's name, format and place — and, once that
    /// name is taken, whether to replace it.
    Pack(PackDialog),
    TextInput {
        kind: TextInputKind,
        field: TextField,
        /// The focus is on the field rather than the buttons; see
        /// `Transfer::editing`.
        editing: bool,
    },
    Rename {
        field: TextField,
        editing: bool,
        src: PathBuf,
    },
    /// Rename Selected, after the editor closed with a valid edit: shows what
    /// will change and — defaulting to Cancel — which existing files would
    /// be replaced, before anything is touched.
    ConfirmRenameSelected {
        dir: PathBuf,
        plan: Plan,
    },
    ConfirmQuit,
    /// Save As (or a first save) onto a file that's already there: replace
    /// it? No is the default, as for every overwrite.
    ConfirmSaveAs {
        target: PathBuf,
    },
    /// Closing the built-in editor (or quitting) with unsaved changes:
    /// Save, Don't Save or Cancel, as in Notepad — never silently lost.
    UnsavedChanges {
        /// Quit once the editor is closed, if this was Quit.
        quit_after: bool,
        /// The focused button: 0 Save, 1 Don't Save, 2 Cancel.
        focused: usize,
    },
    /// F8 in the Changes view: discard a change, or delete an untracked
    /// (or newly staged) file. Cancel is the default.
    ConfirmChange(ChangeConfirm),
    Settings {
        selected: usize,
        /// Values as they were when the dialog opened, so Esc can revert
        /// toggles made during this session instead of just closing.
        original: Vec<bool>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingItem {
    /// Not a setting of its own: switches `INFO_PRESET_GROUP` together,
    /// and shows which end they all stand at (neither when mixed).
    InfoPreset,
    WaitAfterShellCommand,
    HideHiddenFiles,
    InternalPreview,
    BuiltinEditor,
    EditorFocusMode,
    MouseCapture,
    ClassicStyle,
    StartLeftInCwd,
    UseTrash,
    ColumnHeaders,
    PaneTotals,
    GitStatus,
    SyntaxHighlight,
    LineNumbers,
    ShadedGutter,
    ReadableDiffs,
}

impl SettingItem {
    pub const ALL: &'static [SettingItem] = &[
        // The preset, then its group (`INFO_PRESET_GROUP`, in its order)
        // drawn indented under it, then the rest below a divider.
        SettingItem::InfoPreset,
        SettingItem::ColumnHeaders,
        SettingItem::PaneTotals,
        SettingItem::GitStatus,
        SettingItem::LineNumbers,
        SettingItem::ReadableDiffs,
        SettingItem::ShadedGutter,
        SettingItem::WaitAfterShellCommand,
        SettingItem::HideHiddenFiles,
        SettingItem::InternalPreview,
        SettingItem::BuiltinEditor,
        SettingItem::EditorFocusMode,
        SettingItem::MouseCapture,
        SettingItem::ClassicStyle,
        SettingItem::StartLeftInCwd,
        SettingItem::UseTrash,
        // Not offered in a build without the colours (the `syntax`
        // feature); what was saved is kept as it was.
        #[cfg(feature = "syntax")]
        SettingItem::SyntaxHighlight,
    ];

    /// One of the switches "Full info / Minimum info" moves together.
    pub fn in_info_preset_group(&self) -> bool {
        INFO_PRESET_GROUP.iter().any(|(member, _)| member == self)
    }

    /// The two sides of this setting's switch, left then right: each
    /// side's label and the value choosing it sets. Which side holds
    /// `true` is per setting, so labels can be swapped here freely without
    /// touching the stored flag's name or meaning.
    pub fn sides(&self) -> [(&'static str, bool); 2] {
        match self {
            SettingItem::InfoPreset => [("Full info", true), ("Minimum info", false)],
            SettingItem::WaitAfterShellCommand => {
                [("Return immediately", false), ("Wait for Enter", true)]
            }
            SettingItem::HideHiddenFiles => {
                [("Show hidden files", false), ("Hide hidden files", true)]
            }
            SettingItem::InternalPreview => {
                [("External pager (F3)", false), ("Built-in preview", true)]
            }
            SettingItem::BuiltinEditor => {
                [("Built-in editor (F4)", true), ("External editor", false)]
            }
            SettingItem::EditorFocusMode => {
                [("Regular editor view", false), ("Focus mode editor", true)]
            }
            SettingItem::MouseCapture => [("Terminal mouse", false), ("App mouse clicks", true)],
            SettingItem::ClassicStyle => [
                ("Terminal theme colors", false),
                ("Classic NC colors", true),
            ],
            SettingItem::StartLeftInCwd => [
                ("Restore last session", false),
                ("Start in launch dir", true),
            ],
            SettingItem::UseTrash => [
                ("F8 deletes permanently", false),
                ("F8 moves to trash", true),
            ],
            SettingItem::ColumnHeaders => [("Show column headers", true), ("No headers", false)],
            SettingItem::PaneTotals => [("Show status bars", true), ("Plain panes", false)],
            SettingItem::GitStatus => [("Show git status", true), ("No git status", false)],
            SettingItem::SyntaxHighlight => [("Syntax highlighting", true), ("Plain text", false)],
            SettingItem::LineNumbers => [("Line numbers", true), ("No line numbers", false)],
            SettingItem::ShadedGutter => {
                [("Numbers by a line", false), ("Numbers on a shade", true)]
            }
            SettingItem::ReadableDiffs => [("Git diff (+/-)", false), ("Readable diff", true)],
        }
    }

    /// Stable identifier used in the persisted settings file, independent
    /// of the display label so relabeling doesn't break saved settings.
    pub fn key(&self) -> &'static str {
        match self {
            // Never written: it's read off its group.
            SettingItem::InfoPreset => "info_preset",
            SettingItem::WaitAfterShellCommand => "wait_after_shell_command",
            SettingItem::HideHiddenFiles => "hide_hidden_files",
            SettingItem::InternalPreview => "internal_preview",
            SettingItem::BuiltinEditor => "builtin_editor",
            SettingItem::EditorFocusMode => "editor_focus_mode",
            SettingItem::MouseCapture => "mouse_capture",
            SettingItem::ClassicStyle => "classic_style",
            SettingItem::StartLeftInCwd => "start_left_in_cwd",
            SettingItem::PaneTotals => "pane_totals",
            SettingItem::UseTrash => "use_trash",
            SettingItem::ColumnHeaders => "column_headers",
            SettingItem::GitStatus => "git_status",
            SettingItem::SyntaxHighlight => "syntax_highlight",
            SettingItem::LineNumbers => "line_numbers",
            SettingItem::ShadedGutter => "shaded_line_numbers",
            SettingItem::ReadableDiffs => "readable_diffs",
        }
    }
}

/// What "Full info / Minimum info" switches, each with its Full value
/// (Minimum is the other one). Nothing else follows it.
pub const INFO_PRESET_GROUP: [(SettingItem, bool); 5] = [
    (SettingItem::ColumnHeaders, true),
    (SettingItem::PaneTotals, true),
    (SettingItem::GitStatus, true),
    (SettingItem::LineNumbers, true),
    (SettingItem::ReadableDiffs, false),
];

/// Wrap Lines, for the editor and the quick view alike: kept with the
/// settings but not in the Settings dialog, since it's switched from the
/// menus (Options, and the editor's Edit).
const WRAP_LINES_KEY: &str = "wrap_lines";

/// What the unsaved-changes prompt was opened for, done once it's answered
/// — or, when Save there has to ask for a name first (Save As), once that's
/// saved.
enum AfterPrompt {
    /// Esc: close the editor.
    Close,
    /// Quit the program.
    Quit,
    /// F4 on another file: that one, already opened (so a file the editor
    /// can't open never costs the changes asked about).
    Edit(Box<Editor>),
    /// F3: close the editor and show the quick view.
    QuickView,
    /// Command > Open Editor: an untitled one in its place.
    Untitled,
}

/// What's been seen of the edited file on disk, beyond what the editor
/// itself knows; it goes with the file (see `App::install_editor`).
#[derive(Debug, Default)]
struct EditedFileWatch {
    /// Where it went, if it was renamed or moved in the app (from the
    /// list): Save then suggests that name.
    moved_to: Option<PathBuf>,
    /// The note about it gone (or replaced) has been shown; not again.
    noted: bool,
    /// Seen missing once: looked at again before it counts as gone, as a
    /// program saving it by deleting and writing anew leaves a moment
    /// without it.
    missing_once: bool,
}

/// Go to line's field: `12`, or `12:5` for a column too (both counted from
/// 1; 0 is taken as 1). `None` with nothing typed.
fn parse_goto_line(typed: &str) -> Result<Option<(usize, Option<usize>)>, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Ok(None);
    }
    let number = |text: &str| text.trim().parse::<usize>().ok().map(|n| n.max(1));
    let parsed = match typed.split_once(':') {
        Some((line, col)) => number(line).zip(number(col)).map(|(l, c)| (l, Some(c))),
        None => number(typed).map(|line| (line, None)),
    };
    parsed
        .map(Some)
        .ok_or_else(|| format!("Not a line number: {typed}"))
}

/// `path` with its `.` and `..` taken out by name, as the user means them
/// ("next to the file, one directory up") — not by resolving links, which
/// would turn a path the panes show (`/var/…` on macOS, a short name on
/// Windows) into another spelling of it that they don't recognise.
fn without_dots(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The F1 page about the built-in editor, which F1 opens straight onto from
/// the editor: an index into `ui::HELP_PAGES` (which checks that it is).
pub const EDITOR_HELP_PAGE: usize = 2;

/// Ctrl+F in F3's quick view of a text file: the editor's own search, run on
/// an editor holding the text the preview shows (never shown itself, never
/// saved) — its find bar, matches and selection are what the preview
/// highlights.
pub struct PreviewFind {
    /// The previewed file this is for; another one starts afresh.
    pub target: PathBuf,
    pub text: Editor,
    /// The preview only loads the start of a big file, and so only that is
    /// searched.
    pub truncated: bool,
    /// The text it searches, as the preview had it: a file that changes
    /// under the quick view gets a fresh find (see `refresh_from_disk`).
    source: std::sync::Arc<Vec<String>>,
}

/// What the quick view is of: a path, and in the Changes view the group its
/// row is in, or the commit it's a file of.
type PreviewKey = (PathBuf, Option<crate::git_diff::Group>, Option<String>);

/// What the other pane showed before F4 put the editor there, brought back
/// when it closes: typically F3's quick view of the same file, scrolled
/// where it was.
#[derive(Debug, Clone, Copy)]
struct ViewBeforeEditor {
    quick_view: bool,
    preview_focus: bool,
    preview_scroll: usize,
    preview_scroll_x: usize,
    /// Wrap Lines then: switched in the editor meanwhile, the scroll is
    /// brought over to the new rows.
    wrap_lines: bool,
}

/// A request to suspend the TUI and hand the terminal to an external
/// process. `main` owns the `Terminal` so it performs the actual
/// suspend/spawn/resume; `App` just records what it wants run.
pub enum ExternalRequest {
    View(PathBuf),
    Edit(PathBuf),
    Shell {
        command: String,
        cwd: PathBuf,
    },
    RevealTerminal,
    /// Show an image full-screen on the Linux console, where `xdg-open`
    /// has no desktop to open it in.
    #[cfg(target_os = "linux")]
    ShowImage(PathBuf),
    /// Open `list_file` (the names, one per line) in $EDITOR, then hand
    /// the result to `App::finish_bulk_rename`.
    RenameSelected {
        list_file: PathBuf,
        dir: PathBuf,
        names: Vec<String>,
    },
}

pub struct App {
    pub left: Pane,
    pub right: Pane,
    pub active: Side,
    pub should_quit: bool,
    pub menu_open: bool,
    pub menu_category: usize,
    pub menu_item: usize,
    /// The first row the open dropdown shows, when it's taller than the
    /// screen: a place in `menu_view`, kept in step with `menu_item` while
    /// drawing and moved by the mouse wheel.
    pub menu_scroll: usize,
    /// The open dropdown's rows as last drawn, by item index: all of the
    /// category's items, or on a short screen fewer — no separators, then
    /// no grayed-out items either (see `ui::menu_view`).
    pub menu_view: Vec<usize>,
    /// How many of `menu_view` the dropdown had room for when last drawn.
    pub menu_view_rows: usize,
    pub status_message: String,
    pub dialog: Dialog,
    /// Which button of the current dialog's `[ Primary ]  [ Cancel ]` row
    /// has keyboard focus — Left/Right toggle it, Enter activates whichever
    /// is focused. Reset by each `request_*`/dialog-opening call to that
    /// dialog's safe default (`false` = primary, matching `y`/`n` shortcuts
    /// still working independently of focus).
    pub dialog_cancel_focused: bool,
    pub external_request: Option<ExternalRequest>,
    pub help_open: bool,
    /// Which F1 help page is shown (an index into `ui::HELP_PAGES`, below
    /// `ui::HELP_PAGE_COUNT`) — Left/Right flip between them while help is
    /// open.
    pub help_page: usize,
    /// Command > Show Logs: a full-screen view of the recent contents of
    /// the error/status log file, closed by any key like help.
    pub logs_open: bool,
    /// Command > About: program name, version and author, closed by any
    /// key like help.
    pub about_open: bool,
    /// A blocking "in your face" popup for the most recent error (e.g.
    /// "Access is denied" entering a locked directory) — unlike
    /// `status_message`, which only reaches the log file, this demands a
    /// keypress to dismiss so it can't be missed. Not shown for routine
    /// confirmations (`set_status`), only real failures (`set_error`).
    pub error_dialog: Option<String>,
    /// The popup in `error_dialog` is a plain note rather than a failure
    /// (`set_notice`): drawn like any other dialog, not in alarm red.
    pub error_dialog_is_notice: bool,
    pub command_line: String,
    /// While Command > Quick Search is active: what's been typed so far
    /// (shown in place of the command line), the cursor jumping to the
    /// first entry whose name contains it.
    pub quick_search: Option<String>,
    /// The Copy/Move running on a worker thread, if any (only one at a
    /// time).
    pub job: Option<Job>,
    /// Enter (or File > Extract) on an archive not in the cache: indexed in
    /// the background, the box over the panes saying so, Esc giving up.
    pub archive_load: Option<ArchiveLoad>,
    /// Goes up whenever an archive load starts or is given up, so a result
    /// for one no longer wanted is dropped, never applied.
    archive_generation: u64,
    /// Archives panes are in that changed on disk, being indexed again —
    /// the panes listing them as they were meanwhile.
    reindexing: Vec<(PathBuf, Background<Arc<Archive>>)>,
    /// See `Indexer`.
    indexer: Indexer,
    /// Whether that job's progress window is shown on top; `false` once
    /// it's been sent to the background.
    pub job_visible: bool,
    /// Which button of the progress window has focus: Background (`false`)
    /// or Cancel (`true`).
    pub job_cancel_focused: bool,
    /// Quit was confirmed while a job that can't stop mid-item (a Trash
    /// that copies) was running: it's been told to cancel, and the app
    /// quits as soon as it has finished the item it was on.
    pub quit_when_job_done: bool,
    /// Whether running a command from the command line pauses with
    /// "Press Enter to continue" afterward, or returns straight to the
    /// panels (output can still be seen later via Ctrl+O).
    pub wait_after_shell_command: bool,
    /// Whether the inactive pane shows a live preview of the active pane's
    /// selected entry instead of its own listing (F3, as in Total
    /// Commander's Quick View).
    pub quick_view: bool,
    /// While `quick_view` is on, whether Tab has moved keyboard focus onto
    /// the preview pane (so arrows scroll it) instead of the file listing.
    pub preview_focus: bool,
    /// Lines scrolled down within the current preview's in-memory buffer.
    pub preview_scroll: usize,
    /// How far the quick view is scrolled sideways, in cells — only while
    /// Wrap Lines is off.
    pub preview_scroll_x: usize,
    /// F3 (or Options > Hex View) with the quick view's keyboard: the file
    /// shown as hex (`Some(true)`) or as it usually is (`Some(false)`).
    /// A binary file is hex all the same. `None`: as it comes. Back to
    /// `None` on another file.
    pub preview_hex: Option<bool>,
    /// The byte at the hex view's top: kept as a byte, not a row, so a
    /// pane of another width (another count of bytes a row) starts at the
    /// same place. Drawn from the start of its row.
    pub preview_hex_top: u64,
    /// Whether a file reads as text the editor takes, as last checked for
    /// File > Open: its path, modification time and size, and the answer.
    /// The menu asks on every draw; the file is read again only once it's
    /// another or has changed.
    reads_as_text: std::cell::RefCell<Option<TextCheck>>,
    /// The path the preview was last built for, so a change in selection
    /// (arrow keys, entering a directory, cd, ...) can reset the scroll
    /// position for the newly previewed entry.
    last_preview_target: Option<PreviewKey>,
    /// Pictures for the quick-view pane.
    pub image_preview: ImagePreview,
    /// Whether F3 (View) shows the internal quick preview or shells out to
    /// $PAGER/less, per the "F3 View uses the internal quick preview"
    /// setting.
    pub internal_preview: bool,
    /// Whether F4 edits in the built-in editor rather than $EDITOR, per the
    /// "Built-in editor" setting.
    pub builtin_editor: bool,
    /// The "Focus mode editor" setting: the full-screen editor hides the
    /// menu bar until F9 or Alt+letter calls it up.
    pub editor_focus_mode: bool,
    /// Edit > Wrap Lines, for every file the built-in editor opens.
    pub wrap_lines: bool,
    /// The format Pack offers first: the one it made last.
    pub pack_format: Format,
    /// The file open in the built-in editor, if any. While it's open it has
    /// the keyboard (after any dialog or the menu on top of it).
    pub editor: Option<Editor>,
    /// Tab in the editor (in its pane): the keyboard is the file list's,
    /// as if no editor were open, until Tab gives it back. The two never
    /// share a key.
    pub list_focus: bool,
    /// What F3 or F4 on the list beside the editor asked for, to do once
    /// the unsaved-changes prompt is answered.
    after_prompt: Option<AfterPrompt>,
    /// F2 from the editor itself: the rename is of the edited file, which
    /// the editor then follows (renames from the list it doesn't).
    renaming_edited_file: bool,
    /// What's been seen of the edited file on disk (see `check_edited_file`).
    watch: EditedFileWatch,
    /// Find in the quick view, for the file it shows.
    pub preview_find: Option<PreviewFind>,
    /// What the quick view's find looked for last, kept from one previewed
    /// file to the next for F3.
    preview_last_search: String,
    view_before_editor: Option<ViewBeforeEditor>,
    pub clipboard: Clipboard,
    /// Screen areas of the editor in the last drawn frame — its whole box,
    /// and just the text inside — for the mouse.
    pub editor_area: Rect,
    pub editor_text_area: Rect,
    /// Whether the terminal's mouse reporting should be claimed at all.
    /// When off, scroll/click inside PC do nothing, but the terminal's own
    /// native mouse behavior (its scrollback, text selection, any
    /// mouse-driven shortcuts like font zoom) works normally — the two are
    /// mutually exclusive at the terminal-protocol level, so this can't be
    /// "both at once". `main` reads this each loop iteration and issues
    /// the actual Enable/DisableMouseCapture sequence when it changes.
    pub mouse_capture: bool,
    /// Whether panes render with the fixed classic-DOS Norton Commander
    /// palette (blue background, cyan/white text) instead of following
    /// the terminal's own theme.
    pub classic_style: bool,
    /// Whether the left pane starts each new run in the directory `pc` was
    /// launched from, instead of restoring where it was left last session
    /// (the right pane always restores its last session directory either
    /// way). Only takes effect on the next launch, not live.
    pub start_left_in_cwd: bool,
    /// Whether the panes have a status bar at the bottom — the cursor's
    /// entry, the repo's changes or the marked files' summary — and the
    /// quick view one with its summary (else on its bottom border).
    pub pane_totals: bool,
    /// Whether F8 sends items to the desktop trash (recoverable) instead of
    /// deleting them for good. Shift+F8 always deletes permanently.
    pub use_trash: bool,
    /// Whether each pane starts with a Name/Size/Date header row (classic
    /// NC), which then also carries the sort arrow; otherwise the sort is
    /// shown on the pane's top border.
    pub column_headers: bool,
    /// Whether panes in a git work tree show each entry's git state, and
    /// the branch and the repo's change counts in the status row.
    pub git_status: bool,
    /// Whether the quick view and the editor colour text by its syntax
    /// (built with the `syntax` feature only; see `crate::syntax`).
    pub syntax_highlight: bool,
    /// Whether the quick view and the editor number the lines of a text
    /// file down their left.
    pub line_numbers: bool,
    /// How the line numbers' column is set off from the text: a thin line
    /// down its right (off), or a shade of its own behind it (on).
    pub shaded_gutter: bool,
    /// The readable diff view as the setting has it: what F3 starts with.
    /// Ctrl+D switches the view (the panes' `readable_diff`) for the
    /// session only, leaving this — and so what's saved — as it is.
    pub readable_diffs: bool,
    /// Cells the quick view's line numbers took in the last drawn frame
    /// (0 for none), left of `preview_visible_width`.
    pub preview_gutter: usize,
    /// Whether `git` can be run here, found once at startup: without it
    /// git is off for the session (no status, no Changes view, the setting
    /// greyed out) while the saved `git_status` stays as it was.
    pub git_available: bool,
    /// Height (in text rows) of the preview pane in the last drawn frame,
    /// so scrolling can stop once the last line reaches the bottom of the
    /// visible area instead of scrolling it away entirely.
    pub preview_visible_lines: usize,
    /// Width (in columns) of the preview pane's content area in the last
    /// drawn frame, needed to compute how many rows text wraps to.
    pub preview_visible_width: usize,
    /// Height (in rows) of a file-listing pane in the last drawn frame,
    /// used to size a PgUp/PgDown page jump.
    pub pane_visible_lines: usize,
    /// Detached external viewers (e.g. an image viewer opened via
    /// `xdg-open`) that were spawned without waiting for them to exit, kept
    /// around only so their exit status can be reaped and avoid zombies.
    background_children: Vec<Child>,
    /// Persisted across frames (unlike a fresh `ListState::default()` each
    /// draw) so ratatui's own scroll-to-keep-selected-visible logic works
    /// incrementally instead of recomputing from offset zero every time —
    /// otherwise the highlighted row gets pinned to the bottom of a long
    /// listing while moving up, only settling into place near the top.
    pub left_list_state: ListState,
    pub right_list_state: ListState,
    /// Screen areas of the two panes in the last drawn frame (list or
    /// preview, whichever is showing), used to hit-test mouse events.
    pub left_pane_area: Rect,
    pub right_pane_area: Rect,
    /// The left side's share of the panes' width, in per-mille
    /// (`EQUAL_SPLIT` for 50/50), as the divider between them was dragged
    /// to: kept as a share so a resized terminal scales it. The drawing
    /// holds each side to its minimum width (see `ui::split_panes`).
    pub split: u16,
    /// The divider between the two sides in the last drawn frame — the
    /// left side's right border and the right side's left one — where a
    /// press starts dragging it. Empty when there's nothing to drag (a
    /// full-screen editor, a screen too narrow).
    pub split_handle: Rect,
    /// While the divider is being dragged: how far right of the left
    /// side's right border the press was (0 on it, 1 on the right side's
    /// left one), so the divider doesn't jump a cell when the drag starts.
    pub split_drag: Option<u16>,
    /// Clickable regions of the last drawn F-key bar: each tile's screen
    /// area paired with the action pressing that F-key would run (`None`
    /// for F9, which opens the menu instead of running an action).
    pub fn_key_tiles: Vec<(Rect, Option<Action>)>,
    /// Clickable regions of the top menu bar's category labels (File,
    /// Options, Command), paired with each one's index into the menu bar.
    pub menu_bar_tiles: Vec<(Rect, usize)>,
    /// Clickable regions of the open dropdown's items, paired with each
    /// one's index into the current category's item list. Empty unless
    /// `menu_open`.
    pub menu_item_tiles: Vec<(Rect, usize)>,
    /// Clickable parts of the topmost dialog in the last drawn frame (see
    /// `DialogHit`), recorded by the shared dialog frame as it draws them.
    /// Empty with no dialog open.
    pub dialog_tiles: Vec<(Rect, DialogHit)>,
    /// The panes' rows and column headers in the last drawn frame (see
    /// `PaneHits`), recorded as they're drawn.
    pub left_pane_hits: PaneHits,
    pub right_pane_hits: PaneHits,
    /// The last click on a pane's row: when, and which row of which pane,
    /// for a second one there soon after to open it (see `main.rs`).
    pub last_click: Option<(Instant, Side, usize)>,
    /// When the last scroll-wheel event was processed, to debounce
    /// duplicate events some terminals/compositors emit for a single
    /// physical wheel click (see `debounced_scroll`).
    last_scroll_at: Option<Instant>,
    /// When the panes were last checked for changes on disk.
    last_refresh_check: Option<Instant>,
    /// A note from that check, waiting for whatever's open to close.
    pending_notice: Option<String>,
    /// A short message on the screen's bottom row (`flash`), and until
    /// when: it goes by itself, or with the next key or click.
    pub flash: Option<(String, Instant)>,
    /// Where the path in the quick view's and the editor's titles was
    /// drawn, for a click to copy it (empty while they aren't shown).
    pub preview_title: Rect,
    pub editor_title: Rect,
    /// `pce`: the editor is all there is (see `App::editor_only`). The
    /// one mark of that mode; what differs in it asks this.
    pub editor_only: bool,
    /// `pce`: a save over the file in place failed part-way, so the file
    /// may be damaged — and unless a later save worked, `pce` says so and
    /// ends with a failure, for git, crontab or sudoedit not to take it.
    pub damaged_file: Option<PathBuf>,
}

/// Directories named on the command line (`pc LEFT [RIGHT]`), already
/// checked and absolute. Each one overrides where that pane would otherwise
/// start.
#[derive(Debug, Default)]
pub struct StartDirs {
    pub left: Option<PathBuf>,
    pub right: Option<PathBuf>,
}

impl App {
    /// For tests: with no saved state to start from (see `state::test_dir`)
    /// and PC's own clipboard, so a test can never touch the desktop's.
    #[cfg(test)]
    pub fn new() -> Result<Self> {
        let mut app = Self::with_start_dirs(StartDirs::default())?;
        app.clipboard = Clipboard::internal();
        Ok(app)
    }

    pub fn with_start_dirs(start_dirs: StartDirs) -> Result<Self> {
        Self::build(start_dirs, false)
    }

    /// `pce`: the built-in editor alone, on `editor`, full screen — no
    /// panes to show, and none of their saved state read or written (the
    /// two kept behind the editor are just the current directory, for Save
    /// As of an untitled text to start from). Closing it ends the program.
    pub fn editor_only(mut editor: Editor) -> Result<Self> {
        let mut app = Self::build(StartDirs::default(), true)?;
        editor.full_screen = true;
        app.install_editor(editor);
        app.view_before_editor = None;
        Ok(app)
    }

    fn build(start_dirs: StartDirs, editor_only: bool) -> Result<Self> {
        // `pce` doesn't need the directory it's run in to be readable, or
        // still there: its panes are never listed.
        let cwd = if editor_only {
            env::current_dir().unwrap_or_default()
        } else {
            env::current_dir()?
        };
        let saved_settings = state::load_settings();
        let start_left_in_cwd = saved_settings
            .get(SettingItem::StartLeftInCwd.key())
            .copied()
            .unwrap_or(true);
        let pane_totals = saved_settings
            .get(SettingItem::PaneTotals.key())
            .copied()
            .unwrap_or(true);
        let last_dirs = if editor_only { None } else { state::load() };
        let (left_dir, right_dir) = match last_dirs {
            Some(last) if start_left_in_cwd => (cwd.clone(), last.right),
            Some(last) => (last.left, last.right),
            None => (cwd.clone(), cwd),
        };
        // An explicitly named directory beats both the launch dir and the
        // "Restore last session" setting.
        let left_dir = start_dirs.left.unwrap_or(left_dir);
        let right_dir = start_dirs.right.unwrap_or(right_dir);
        let wait_after_shell_command = saved_settings
            .get(SettingItem::WaitAfterShellCommand.key())
            .copied()
            .unwrap_or(true);
        let hide_hidden_files = saved_settings
            .get(SettingItem::HideHiddenFiles.key())
            .copied()
            .unwrap_or(false);
        let internal_preview = saved_settings
            .get(SettingItem::InternalPreview.key())
            .copied()
            .unwrap_or(true);
        let builtin_editor = saved_settings
            .get(SettingItem::BuiltinEditor.key())
            .copied()
            .unwrap_or(true);
        let editor_focus_mode = saved_settings
            .get(SettingItem::EditorFocusMode.key())
            .copied()
            .unwrap_or(false);
        let wrap_lines = saved_settings.get(WRAP_LINES_KEY).copied().unwrap_or(false);
        let mouse_capture = saved_settings
            .get(SettingItem::MouseCapture.key())
            .copied()
            .unwrap_or(true);
        let classic_style = saved_settings
            .get(SettingItem::ClassicStyle.key())
            .copied()
            .unwrap_or(false);
        let use_trash = saved_settings
            .get(SettingItem::UseTrash.key())
            .copied()
            // Android has no trash to move files to.
            .unwrap_or(!cfg!(target_os = "android"));
        let column_headers = saved_settings
            .get(SettingItem::ColumnHeaders.key())
            .copied()
            .unwrap_or(true);
        let git_status = saved_settings
            .get(SettingItem::GitStatus.key())
            .copied()
            .unwrap_or(true);
        let syntax_highlight = saved_settings
            .get(SettingItem::SyntaxHighlight.key())
            .copied()
            .unwrap_or(true);
        let line_numbers = saved_settings
            .get(SettingItem::LineNumbers.key())
            .copied()
            .unwrap_or(false);
        let shaded_gutter = saved_settings
            .get(SettingItem::ShadedGutter.key())
            .copied()
            .unwrap_or(false);
        let readable_diffs = saved_settings
            .get(SettingItem::ReadableDiffs.key())
            .copied()
            .unwrap_or(true);
        let mut app = App {
            left: if editor_only {
                Pane::unlisted(left_dir)
            } else {
                Pane::new(left_dir, hide_hidden_files)?
            },
            right: if editor_only {
                Pane::unlisted(right_dir)
            } else {
                Pane::new(right_dir, hide_hidden_files)?
            },
            active: Side::Left,
            should_quit: false,
            menu_open: false,
            menu_category: 0,
            menu_item: 0,
            menu_scroll: 0,
            menu_view: Vec::new(),
            menu_view_rows: 0,
            status_message: String::new(),
            dialog: Dialog::None,
            dialog_cancel_focused: false,
            external_request: None,
            help_open: false,
            help_page: 0,
            logs_open: false,
            about_open: false,
            error_dialog: None,
            error_dialog_is_notice: false,
            command_line: String::new(),
            quick_search: None,
            job: None,
            archive_load: None,
            archive_generation: 0,
            reindexing: Vec::new(),
            indexer: Arc::new(|path, cancel| crate::archive::index(path, Some(cancel))),
            job_visible: false,
            job_cancel_focused: false,
            quit_when_job_done: false,
            wait_after_shell_command,
            quick_view: false,
            preview_focus: false,
            preview_scroll: 0,
            preview_scroll_x: 0,
            preview_hex: None,
            preview_hex_top: 0,
            reads_as_text: std::cell::RefCell::new(None),
            last_preview_target: None,
            image_preview: ImagePreview::default(),
            internal_preview,
            builtin_editor,
            editor_focus_mode,
            wrap_lines,
            pack_format: remembered_pack_format(state::load_pack_format()),
            editor: None,
            list_focus: false,
            after_prompt: None,
            renaming_edited_file: false,
            watch: EditedFileWatch::default(),
            preview_find: None,
            preview_last_search: String::new(),
            view_before_editor: None,
            clipboard: Clipboard::new(),
            editor_area: Rect::default(),
            editor_text_area: Rect::default(),
            mouse_capture,
            classic_style,
            start_left_in_cwd,
            pane_totals,
            use_trash,
            column_headers,
            git_status,
            syntax_highlight,
            line_numbers,
            shaded_gutter,
            readable_diffs,
            preview_gutter: 0,
            // Tests choose for themselves, whatever the host has.
            git_available: cfg!(test) || crate::git::available(),
            preview_visible_lines: 0,
            preview_visible_width: 0,
            pane_visible_lines: 0,
            background_children: Vec::new(),
            left_list_state: ListState::default(),
            right_list_state: ListState::default(),
            left_pane_area: Rect::default(),
            right_pane_area: Rect::default(),
            split: if editor_only {
                EQUAL_SPLIT
            } else {
                state::load_split().unwrap_or(EQUAL_SPLIT)
            },
            split_handle: Rect::default(),
            split_drag: None,
            fn_key_tiles: Vec::new(),
            menu_bar_tiles: Vec::new(),
            menu_item_tiles: Vec::new(),
            dialog_tiles: Vec::new(),
            left_pane_hits: PaneHits::default(),
            right_pane_hits: PaneHits::default(),
            last_click: None,
            last_scroll_at: None,
            last_refresh_check: None,
            pending_notice: None,
            flash: None,
            preview_title: Rect::default(),
            editor_title: Rect::default(),
            editor_only,
            damaged_file: None,
        };
        app.set_readable_diff(readable_diffs);
        if !editor_only {
            app.restore_sorts();
        }
        Ok(app)
    }

    /// Where the panes were, for the next start — not for `pce`, which
    /// has none of its own.
    pub fn save_state(&self) {
        if self.editor_only {
            return;
        }
        state::save(self.left.real_dir(), self.right.real_dir());
        state::save_sorts(
            (self.left.sort_key, self.left.sort_reversed),
            (self.right.sort_key, self.right.sort_reversed),
        );
    }

    /// The divider between the two sides moved to `permille` of the
    /// panes' width for the left one, kept for the next start.
    pub fn set_split(&mut self, permille: u16) {
        self.split = permille;
        if !self.editor_only {
            state::save_split(permille);
        }
    }

    /// Restores each pane's sort from last session.
    fn restore_sorts(&mut self) {
        let Some((left, right)) = state::load_sorts() else {
            return;
        };
        if let Err(err) = self.left.apply_sort(left.0, left.1) {
            self.set_error(format!("Cannot reload left pane: {err}"));
        }
        if let Err(err) = self.right.apply_sort(right.0, right.1) {
            self.set_error(format!("Cannot reload right pane: {err}"));
        }
    }

    /// The menu text for `action`: the Sort item matching the active
    /// pane's current sort gets its direction arrow appended, and in the
    /// Changes view Rename and Delete say what F2 and F8 do to the row, as
    /// the F-key bar does.
    pub fn menu_label(&self, action: Action) -> String {
        if let Some(label) = self.changes_fn_key_label(action) {
            return label.to_string();
        }
        let key = match action {
            Action::SortByName => SortKey::Name,
            Action::SortByExtension => SortKey::Extension,
            Action::SortBySize => SortKey::Size,
            Action::SortByDate => SortKey::Modified,
            _ => return action.label().to_string(),
        };
        let pane = self.active_pane_ref();
        if pane.sort_key == key {
            let arrow = if pane.sort_descending() {
                '\u{2193}'
            } else {
                '\u{2191}'
            };
            format!("{} {arrow}", action.label())
        } else {
            action.label().to_string()
        }
    }

    /// Records an unexpected failure (I/O errors etc.) to the log — for
    /// routine confirmations ("Deleted x.txt"), use `set_status` instead.
    pub fn set_error(&mut self, message: String) {
        logging::log_error(&message);
        self.status_message = message.clone();
        self.error_dialog = Some(message);
        self.error_dialog_is_notice = false;
    }

    /// Something worth a moment's notice that isn't a failure (a paste cut
    /// to its first line): the same popup as `set_error`, but titled and
    /// colored as an ordinary note.
    pub fn set_notice(&mut self, message: String) {
        logging::log_info(&message);
        self.status_message = message.clone();
        self.error_dialog = Some(message);
        self.error_dialog_is_notice = true;
    }

    /// A short confirmation ("Copied: …") that needs no answer: shown on
    /// the screen's bottom row for `FLASH_FOR`, gone by itself (or with the
    /// next key or click), no popup to close.
    pub fn flash(&mut self, message: String) {
        logging::log_info(&message);
        self.status_message = message.clone();
        self.flash = Some((message, Instant::now() + FLASH_FOR));
    }

    /// The flash message gone once its time is up at `now`.
    pub fn expire_flash(&mut self, now: Instant) {
        if self.flash.as_ref().is_some_and(|(_, until)| *until <= now) {
            self.flash = None;
        }
    }

    /// How long from `now` till the flash message goes, if there is one:
    /// the event loop waits no longer, to redraw without it then.
    pub fn flash_left(&self, now: Instant) -> Option<Duration> {
        self.flash
            .as_ref()
            .map(|(_, until)| until.saturating_duration_since(now))
    }

    /// Records a routine status confirmation (e.g. "Deleted x.txt") to the
    /// log — there's no dedicated on-screen status line any more; Command >
    /// Show Logs is where these are actually read.
    fn set_status(&mut self, message: String) {
        logging::log_info(&message);
        self.status_message = message;
    }

    /// Ctrl+O: reveal the real terminal underneath the panels (classic NC
    /// behavior) so previous command output/scrollback is visible again.
    pub fn request_reveal_terminal(&mut self) {
        self.external_request = Some(ExternalRequest::RevealTerminal);
    }

    /// Alt+F1: point the left pane at the right pane's current directory.
    pub fn sync_left_to_right_dir(&mut self) -> Result<()> {
        self.left.location = self.right.location.clone();
        self.left.selected = 0;
        if let Err(err) = self.left.reload() {
            self.set_error(format!("Cannot switch left pane: {err}"));
        }
        Ok(())
    }

    /// Alt+F2: point the right pane at the left pane's current directory.
    pub fn sync_right_to_left_dir(&mut self) -> Result<()> {
        self.right.location = self.left.location.clone();
        self.right.selected = 0;
        if let Err(err) = self.right.reload() {
            self.set_error(format!("Cannot switch right pane: {err}"));
        }
        Ok(())
    }

    pub fn active_pane(&mut self) -> &mut Pane {
        match self.active {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        }
    }

    /// Unlike `active_pane`, gets a specific side regardless of keyboard
    /// focus — for mouse interaction, which acts on whatever's under the
    /// pointer rather than whichever pane Tab last selected.
    pub fn pane_mut(&mut self, side: Side) -> &mut Pane {
        match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        }
    }

    /// Where `side`'s rows and headers went in the last drawn frame.
    pub fn pane_hits(&self, side: Side) -> &PaneHits {
        match side {
            Side::Left => &self.left_pane_hits,
            Side::Right => &self.right_pane_hits,
        }
    }

    pub fn pane_ref(&self, side: Side) -> &Pane {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    pub fn active_pane_ref(&self) -> &Pane {
        match self.active {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    pub fn inactive_pane_ref(&self) -> &Pane {
        match self.active {
            Side::Left => &self.right,
            Side::Right => &self.left,
        }
    }

    /// Whether `action` would actually do something given the current
    /// selection, used to gray out inapplicable items in the pulldown menu.
    pub fn action_enabled(&self, action: Action) -> bool {
        let entry = self.active_pane_ref().selected_entry();
        let has_real_selection = entry.is_some_and(|e| e.name != "..");
        let selection_is_file = entry.is_some_and(|e| e.name != ".." && !e.is_dir);

        // While editing, the menus don't offer what would act on the panes
        // behind the editor (see `menu::EDITOR_MENU_BAR`); this keeps any
        // other way to it shut as well. With the file list's keyboard
        // (Tab), the usual menus are back, all but Copy and Move, whose
        // target — the other pane — is under the editor (or the quick view).
        if self.ruled_out(action).is_some() {
            return false;
        }
        if self.editor_has_focus()
            && !matches!(
                action,
                Action::Save
                    | Action::SaveAs
                    | Action::Rename
                    | Action::Close
                    | Action::WrapLines
                    | Action::SelectAll
                    | Action::Find
                    | Action::FindNext
                    | Action::Help
                    | Action::Settings
                    | Action::EqualPanes
                    | Action::About
                    | Action::ShowLogs
                    | Action::Quit
            )
        {
            return false;
        }

        // The Changes view: Enter goes to the file, F3 shows its diff, F4
        // edits it while it's there. Enter goes into an unpushed commit
        // too, and on its `..` back out; F2 and F8 leave commits be.
        if let Some(changes) = &self.active_pane_ref().changes {
            match action {
                Action::Open => {
                    return changes.selected_row().is_some()
                        || changes.selected_commit().is_some()
                        || changes.commit.is_some();
                }
                Action::View => {
                    return changes.selected_row().is_some()
                        || changes.selected_commit_file().is_some();
                }
                Action::Rename | Action::Delete => {
                    return changes.selected_row().is_some();
                }
                // Only where it does more than F8: deletes a file for good.
                Action::DeletePermanently => {
                    return changes.selected_row().is_some_and(|row| {
                        git_diff::discard_action(row).is_ok_and(|a| a.deletes_file())
                    });
                }
                Action::Edit => {
                    return self
                        .changes_file_to_edit()
                        .is_some_and(|file| file.is_file());
                }
                _ => {}
            }
        }

        match action {
            // Wherever Enter (`open_selected`) does something: goes into a
            // directory or an archive, runs a program, opens a medium in
            // the desktop's viewer or a text file in the editor. Not on a
            // file in an archive or a single compressed one (a note only).
            Action::Open => {
                let pane = self.active_pane_ref();
                entry.is_some_and(|e| e.is_dir)
                    || pane.selected_archive_file().is_some()
                    || (!pane.in_archive()
                        && preview::compressed_kind(pane).is_none()
                        && entry.is_some_and(|e| e.is_executable || is_media_file(&e.name)))
                    || self
                        .edit_candidate(false)
                        .is_some_and(|path| self.reads_as_text(&path))
            }
            Action::Extract => {
                self.active_pane_ref().selected_archive_file().is_some()
                    || self.selected_compressed_file().is_some()
            }
            Action::Pack => has_real_selection || !self.active_pane_ref().marked_items().is_empty(),
            Action::Rename
            | Action::Copy
            | Action::Move
            | Action::Delete
            | Action::DeletePermanently
            | Action::SelectFile => has_real_selection,
            // View also works on directories (and "..") — quick-view shows
            // a name-only listing for those.
            Action::View => entry.is_some(),
            Action::Edit => selection_is_file,
            // One item is plain F2 Rename; bulk needs at least two marked.
            Action::RenameSelected => self.active_pane_ref().marked.len() >= 2,
            Action::ShowProgress => self.job.is_some(),
            Action::HexView => self.preview_hex_switchable(),
            // Only where there's something it wraps: the quick view or the
            // editor (the setting is kept for them either way).
            Action::WrapLines => self.quick_view || self.editor.is_some(),
            // `pce` has no panes.
            Action::EqualPanes => !self.editor_only && self.split != EQUAL_SPLIT,
            Action::Separator => false,
            Action::Save
            | Action::SaveAs
            | Action::Close
            | Action::SelectAll
            | Action::Find
            | Action::FindNext => self.editor.is_some(),
            Action::MkDir
            | Action::NewFile
            | Action::SelectFiles
            | Action::UnselectFiles
            | Action::InvertSelection
            | Action::QuickSearch
            | Action::SortByName
            | Action::SortByExtension
            | Action::SortBySize
            | Action::SortByDate
            | Action::Help
            | Action::Settings
            | Action::About
            | Action::ShowTerminal
            | Action::ShowLogs
            | Action::OpenEditor
            | Action::GitChanges
            | Action::Quit => true,
        }
    }

    pub fn toggle_active(&mut self) {
        self.active = match self.active {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
    }

    pub fn toggle_preview_focus(&mut self) {
        self.preview_focus = !self.preview_focus;
    }

    /// Some terminals/compositors (seen especially with Wayland's
    /// high-resolution wheel reporting) occasionally emit two scroll
    /// events for what was physically a single wheel click, arriving only
    /// a few milliseconds apart — nothing a human scrolls that fast.
    /// Returns true (and the caller should ignore the event) if it looks
    /// like one of those duplicates rather than a genuine new click.
    pub fn debounced_scroll(&mut self) -> bool {
        let now = Instant::now();
        let is_duplicate = self
            .last_scroll_at
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(20));
        self.last_scroll_at = Some(now);
        is_duplicate
    }

    /// Rows the current preview actually renders to (wrapped, with Wrap
    /// Lines on) — the right unit for clamping scroll, since a long logical
    /// line can span several visual rows.
    fn preview_wrapped_line_count(&self) -> usize {
        preview::build_preview(self.active_pane_ref())
            .screen_row_count(self.preview_visible_width, self.wrap_lines)
    }

    /// Left/Right with the focus on a preview that isn't wrapped: scrolls it
    /// sideways, a tab stop at a time, no further than the widest line
    /// needs to show its end.
    pub fn scroll_preview_sideways(&mut self, right: bool) {
        if self.wrap_lines || self.preview_shows_hex() {
            return;
        }
        let step = crate::editor::TAB_WIDTH;
        if right {
            let max = preview::build_preview(self.active_pane_ref())
                .widest_line()
                .saturating_sub(self.preview_visible_width);
            self.preview_scroll_x = (self.preview_scroll_x + step).min(max);
        } else {
            self.preview_scroll_x = self.preview_scroll_x.saturating_sub(step);
        }
    }

    /// Edit > Wrap Lines or Options > Wrap Lines, while the quick view shows
    /// text: the same line stays at the top, though the rows above it now
    /// count differently.
    fn rescroll_preview_for_wrap(&mut self, was_wrapped: bool, scroll: usize) -> usize {
        let content = preview::build_preview(self.active_pane_ref());
        let width = self.preview_visible_width;
        let line = content.line_at_row(scroll, width, was_wrapped);
        let max = content
            .screen_row_count(width, self.wrap_lines)
            .saturating_sub(self.preview_visible_lines);
        content.first_row_of(line, width, self.wrap_lines).min(max)
    }

    /// Whether F3 can switch the quick view between hex and what it usually
    /// shows: for a file (on disk, in an archive, a compressed one), not a
    /// listing or a diff.
    pub fn preview_can_hex(&self) -> bool {
        if !self.quick_view || self.editor.is_some() {
            return false;
        }
        let pane = self.active_pane_ref();
        preview::diff_request(pane).is_none()
            && pane.selected_entry().is_some_and(|entry| !entry.is_dir)
    }

    /// Whether the quick view shows the file as hex: always when it's
    /// binary (a NUL in its start) and not a picture being shown, else as
    /// F3 last set it for this file.
    pub fn preview_shows_hex(&self) -> bool {
        if !self.preview_can_hex() {
            return false;
        }
        // A binary file has nothing else to show: hex, whatever F3 set.
        self.preview_is_binary() || self.preview_hex.unwrap_or(false)
    }

    /// Whether the quick view's file is binary (a NUL in its start) and
    /// not a picture being shown: hex is all it has, nothing to switch to.
    fn preview_is_binary(&self) -> bool {
        let pane = self.active_pane_ref();
        matches!(
            preview::build_preview(pane),
            preview::PreviewContent::Binary(_)
        ) && preview::picture_target(pane, self.image_preview.is_detected()).is_none()
    }

    /// Whether F3 (or Options > Hex View) switches the quick view between
    /// hex and text: a file that has hex (`preview_can_hex`) but isn't
    /// binary, whose text would be garbage.
    pub fn preview_hex_switchable(&self) -> bool {
        self.preview_can_hex() && !self.preview_is_binary()
    }

    /// The hex view's bytes and their rows as drawn now, while there's one.
    fn hex_view(&self) -> Option<(HexData, HexLayout)> {
        if !self.preview_shows_hex() {
            return None;
        }
        let data = preview::hex_source(self.active_pane_ref())?;
        let layout = HexLayout::for_width(self.preview_visible_width, data.len);
        Some((data, layout))
    }

    /// F3 / Options > Hex View: hex for this file, or back to how it
    /// usually shows — from its top, either way.
    pub fn toggle_preview_hex(&mut self) {
        if !self.preview_hex_switchable() {
            return;
        }
        self.preview_hex = Some(!self.preview_shows_hex());
        self.preview_hex_top = 0;
        self.preview_scroll = 0;
        self.preview_scroll_x = 0;
        self.preview_find = None;
    }

    /// Moves the hex view, if that's what the quick view shows: `to` gets
    /// the top (at its row's start), the bytes a row and a page, and the
    /// furthest top there is (the last row at the bottom), and says where
    /// to go; that's kept within the file. Returns whether it did.
    fn scroll_hex(&mut self, to: impl FnOnce(u64, u64, u64, u64) -> u64) -> bool {
        let Some((data, layout)) = self.hex_view() else {
            return false;
        };
        let per_row = layout.per_row as u64;
        let rows = self.preview_visible_lines.max(1) as u64;
        let max = layout.rows(data.len).saturating_sub(rows) * per_row;
        let top = (self.preview_hex_top / per_row * per_row).min(max);
        let wanted = to(top, per_row, rows * per_row, max);
        self.preview_hex_top = (wanted / per_row * per_row).min(max);
        true
    }

    /// F5 in the hex view: asks where to go.
    pub fn request_goto(&mut self) {
        if self.hex_view().is_none() {
            return;
        }
        self.dialog = Dialog::TextInput {
            kind: TextInputKind::Goto,
            field: TextField::new(String::new()),
            editing: true,
        };
        self.dialog_cancel_focused = false;
    }

    /// Goto's offset, typed: its row at the top (or as near as the end
    /// lets it), or what's wrong with it.
    fn goto_offset(&mut self, typed: &str) {
        let Some((data, _)) = self.hex_view() else {
            return;
        };
        match hex::parse_goto(typed, data.len) {
            Ok(offset) => {
                self.scroll_hex(|_, _, _, _| offset);
            }
            Err(message) if data.cut => {
                self.set_error(format!("{message}; only the first 1 MB is read"));
            }
            Err(message) => self.set_error(message),
        }
    }

    /// The F-key tile for `key` with the quick view's keyboard, where it
    /// does something of its own there: F3 switches a file to hex and back
    /// ("another view"; dimmed for a diff or a listing, which have no hex,
    /// and as "Text" for a binary file, which has no text),
    /// F5 in hex goes to an offset. F3 is Find Next instead while a search
    /// is going on (see `preview_f3_finds_next`); F4 edits, as in the panel.
    pub fn preview_fn_key(&self, key: &menu::FnKey) -> Option<(&'static str, bool)> {
        if !self.quick_view || !self.preview_focus || self.editor.is_some() {
            return None;
        }
        match key.action {
            Some(Action::View) if self.preview_f3_finds_next() => None,
            // Dimmed on a binary file: no text to switch to.
            Some(Action::View) if self.preview_shows_hex() => {
                Some(("Text", self.preview_hex_switchable()))
            }
            Some(Action::View) => Some(("Hex", self.preview_can_hex())),
            Some(Action::Copy) if self.preview_shows_hex() => Some(("Goto", true)),
            _ => None,
        }
    }

    /// F3/F5 (pressed or clicked) with the quick view's keyboard, where
    /// `preview_fn_key` gives them a job there. Returns whether it took the
    /// key — F3 on a diff or a listing too, which then does nothing.
    pub fn press_preview_fn_key(&mut self, action: Option<Action>) -> bool {
        let Some(key) = menu::FN_KEYS.iter().find(|key| key.action == action) else {
            return false;
        };
        if self.preview_fn_key(key).is_none() {
            return false;
        }
        match action {
            Some(Action::View) => self.toggle_preview_hex(),
            Some(Action::Copy) => self.request_goto(),
            _ => return false,
        }
        true
    }

    /// Whether plain F3 with the quick view's keyboard is Find Next: while
    /// its find bar is open or a match is highlighted (Esc lets go of it).
    /// Otherwise F3 is Hex/Text there; Shift+F3 goes back through a search
    /// whenever there was one (`preview_next_mode`).
    pub fn preview_f3_finds_next(&self) -> bool {
        self.preview_next_mode()
            && (self.preview_find_bar_open()
                || self
                    .preview_find
                    .as_ref()
                    .is_some_and(|find| find.text.selection().is_some()))
    }

    pub fn scroll_preview_up(&mut self) {
        if self.scroll_hex(|top, row, _, _| top.saturating_sub(row)) {
            return;
        }
        self.preview_scroll = self.preview_scroll.saturating_sub(1);
    }

    /// Stops at the point where the last line sits at the bottom of the
    /// preview pane, rather than letting it scroll away past the top.
    pub fn scroll_preview_down(&mut self) {
        if self.scroll_hex(|top, row, _, _| top + row) {
            return;
        }
        let max = self
            .preview_wrapped_line_count()
            .saturating_sub(self.preview_visible_lines);
        self.preview_scroll = (self.preview_scroll + 1).min(max);
    }

    pub fn scroll_preview_to_top(&mut self) {
        self.preview_hex_top = 0;
        self.preview_scroll = 0;
    }

    /// End: same bottom-clamping as `scroll_preview_down` — lands with the
    /// last line at the bottom of the preview, not scrolled past it.
    pub fn scroll_preview_to_bottom(&mut self) {
        if self.scroll_hex(|_, _, _, max| max) {
            return;
        }
        self.preview_scroll = self
            .preview_wrapped_line_count()
            .saturating_sub(self.preview_visible_lines);
    }

    pub fn scroll_preview_page_up(&mut self) {
        if self.scroll_hex(|top, _, page, _| top.saturating_sub(page)) {
            return;
        }
        let page = self.preview_visible_lines.max(1);
        self.preview_scroll = self.preview_scroll.saturating_sub(page);
    }

    pub fn scroll_preview_page_down(&mut self) {
        if self.scroll_hex(|top, _, page, _| top + page) {
            return;
        }
        let page = self.preview_visible_lines.max(1);
        let max = self
            .preview_wrapped_line_count()
            .saturating_sub(self.preview_visible_lines);
        self.preview_scroll = (self.preview_scroll + page).min(max);
    }

    /// The furthest the quick view's text scrolls: its last row at the
    /// bottom.
    fn max_preview_scroll(&self, content: &preview::PreviewContent) -> usize {
        content
            .screen_row_count(self.preview_visible_width, self.wrap_lines)
            .saturating_sub(self.preview_visible_lines)
    }

    /// Cells the quick view's line numbers take, `width` cells wide inside
    /// its frame: none unless the setting's on and it shows a text file (not
    /// as hex) or a diff — whose old and new numbers take a column each.
    pub fn preview_line_gutter(&self, width: usize) -> usize {
        if !self.line_numbers || self.preview_shows_hex() {
            return 0;
        }
        match preview::build_preview(self.active_pane_ref()) {
            preview::PreviewContent::Text(lines) => editor::gutter_width(lines.len(), width),
            preview::PreviewContent::Diff(diff) => {
                let widths = crate::git_diff::number_widths(&diff);
                editor::gutter_if_room(crate::git_diff::gutter_cells(widths), width)
            }
            _ => 0,
        }
    }

    /// Shows diffs in the readable view, or git's own, in both panes.
    fn set_readable_diff(&mut self, readable: bool) {
        self.left.readable_diff = readable;
        self.right.readable_diff = readable;
    }

    /// Ctrl+D while the quick view shows a diff: its other view (readable
    /// or git's own) for the rest of the session, the setting left as
    /// saved. The line at the top stays there, or the nearest one there is
    /// in the other view. Returns whether there was a diff to switch.
    pub fn toggle_diff_view(&mut self) -> bool {
        if !self.quick_view || self.editor.is_some() {
            return false;
        }
        let before = preview::build_preview(self.active_pane_ref());
        let preview::PreviewContent::Diff(diff) = &before else {
            return false;
        };
        let width = self.preview_visible_width;
        let top = before.line_at_row(self.preview_scroll, width, self.wrap_lines);
        // A header or separator at the top: the first line under it.
        let numbers = diff
            .numbers
            .iter()
            .skip(top)
            .find(|numbers| **numbers != (None, None))
            .copied();
        let readable = !self.active_pane_ref().readable_diff;
        self.set_readable_diff(readable);
        let after = preview::build_preview(self.active_pane_ref());
        let row = match (&after, numbers) {
            (preview::PreviewContent::Diff(diff), Some(numbers)) => {
                crate::git_diff::row_matching(diff, numbers).unwrap_or(0)
            }
            _ => 0,
        };
        self.preview_scroll = after
            .first_row_of(row, width, self.wrap_lines)
            .min(self.max_preview_scroll(&after));
        self.preview_scroll_x = 0;
        true
    }

    /// Whether Ctrl+G is Go to line (see `request_goto_line`) rather than
    /// the Changes view: with the keyboard on the editor, or on the quick
    /// view of a file's text, a diff or hex.
    fn ctrl_g_goes_to_line(&self) -> bool {
        if self.editor_has_focus() {
            return true;
        }
        if !self.quick_view || !self.preview_focus || self.editor.is_some() {
            return false;
        }
        self.preview_shows_hex()
            || matches!(
                preview::build_preview(self.active_pane_ref()),
                preview::PreviewContent::Text(_) | preview::PreviewContent::Diff(_)
            )
    }

    /// Ctrl+G with the keyboard on the editor, or on the quick view of a
    /// text file or a diff: asks for a line to go to; in the hex view, for
    /// an offset (as F5 does). Returns whether it asked — anywhere else,
    /// Ctrl+G is the Changes view.
    pub fn request_goto_line(&mut self) -> bool {
        if !self.ctrl_g_goes_to_line() {
            return false;
        }
        if !self.editor_has_focus() && self.preview_shows_hex() {
            self.request_goto();
            return true;
        }
        self.dialog = Dialog::TextInput {
            kind: TextInputKind::GotoLine,
            field: TextField::new(String::new()),
            editing: true,
        };
        self.dialog_cancel_focused = false;
        true
    }

    /// Go to line's answer, typed: the editor's cursor to that line (and
    /// column, given as `12:5`), or the quick view scrolled to have it in
    /// the middle — in a diff, the new file's line, or the nearest one the
    /// diff shows. Past the end is the last line. A line already on screen
    /// doesn't scroll the view.
    fn goto_line(&mut self, typed: &str) {
        let (line, col) = match parse_goto_line(typed) {
            Ok(Some(at)) => at,
            Ok(None) => return,
            Err(message) => return self.set_error(message),
        };
        if self.editor_has_focus() {
            if let Some(editor) = &mut self.editor {
                editor.go_to(line, col.unwrap_or(1));
            }
            return;
        }
        let content = preview::build_preview(self.active_pane_ref());
        let row = match &content {
            preview::PreviewContent::Text(lines) => line.min(lines.len()).saturating_sub(1),
            preview::PreviewContent::Diff(diff) => match crate::git_diff::row_of_line(diff, line) {
                Some(row) => row,
                None => return self.set_status("No lines to go to".to_string()),
            },
            _ => return,
        };
        let first = content.first_row_of(row, self.preview_visible_width, self.wrap_lines);
        let rows = self.preview_visible_lines.max(1);
        if (self.preview_scroll..self.preview_scroll + rows).contains(&first) {
            return;
        }
        self.preview_scroll = first
            .saturating_sub(rows / 2)
            .min(self.max_preview_scroll(&content));
        self.preview_scroll_x = 0;
    }

    /// The quick view's find, for the file it shows now: made on first use
    /// (carrying the last search over), and only for text. `false` when
    /// there's nothing to search.
    fn ensure_preview_find(&mut self) -> bool {
        if self.preview_shows_hex() {
            return false;
        }
        let pane = self.active_pane_ref();
        let Some(target) = pane.preview_target() else {
            return false;
        };
        if self
            .preview_find
            .as_ref()
            .is_some_and(|find| find.target == target)
        {
            return true;
        }
        let truncated = pane
            .selected_entry()
            .is_some_and(|entry| entry.size > preview::PREVIEW_READ_LIMIT as u64);
        let preview::PreviewContent::Text(lines) = preview::build_preview(pane) else {
            return false;
        };
        // A compressed file's size on disk says nothing of how much it
        // unpacks to: the preview's read says whether that was cut.
        let truncated = match preview::compressed_kind(pane) {
            Some(_) => preview::decompressed_is_cut(&target),
            None => truncated,
        };
        let Ok(mut text) = Editor::from_bytes(target.clone(), lines.join("\n").as_bytes()) else {
            return false;
        };
        text.set_last_search(&self.preview_last_search);
        self.preview_find = Some(PreviewFind {
            target,
            text,
            truncated,
            source: std::sync::Arc::clone(&lines.lines),
        });
        true
    }

    /// Whether the quick view has the keyboard and something to find, so
    /// that Shift+F3 finds the previous match there (plain F3 only while
    /// the search is on screen: `preview_f3_finds_next`).
    pub fn preview_next_mode(&self) -> bool {
        if self.editor.is_some()
            || !self.quick_view
            || !self.preview_focus
            || self.preview_shows_hex()
        {
            return false;
        }
        if self.preview_find_bar_open() {
            return true;
        }
        !self.preview_last_search.is_empty()
            && matches!(
                preview::build_preview(self.active_pane_ref()),
                preview::PreviewContent::Text(_)
            )
    }

    pub fn preview_find_bar_open(&self) -> bool {
        self.preview_find
            .as_ref()
            .is_some_and(|find| find.text.find.is_some())
    }

    /// Ctrl+F with the focus on the quick view: its find bar, for a text
    /// file. Returns whether there was one to open (not for a listing, a
    /// binary file or a picture).
    pub fn open_preview_find(&mut self) -> bool {
        if !self.ensure_preview_find() {
            return false;
        }
        self.run_preview_find(|text| text.apply(EditorCommand::Find));
        true
    }

    /// A key while the quick view's find bar is open. Typing and the bar's
    /// keys go to it; `false` for any other key, for the caller to treat
    /// as usual (scrolling the preview, say).
    pub fn preview_find_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if !self.preview_find_bar_open() {
            return false;
        }
        let Some(key) = editor::find_bar_key(code, modifiers) else {
            return false;
        };
        self.run_preview_find(|text| text.find_key(key));
        true
    }

    /// F3/Shift+F3 in the quick view: the next/previous match, the bar open
    /// or not.
    pub fn preview_find_next(&mut self, forward: bool) {
        if !self.ensure_preview_find() {
            return;
        }
        let command = if forward {
            EditorCommand::FindNext
        } else {
            EditorCommand::FindPrevious
        };
        self.run_preview_find(|text| text.apply(command));
    }

    /// Esc in the quick view with a match highlighted (the bar closed):
    /// lets go of it. Returns whether there was one.
    pub fn clear_preview_match(&mut self) -> bool {
        let Some(find) = &mut self.preview_find else {
            return false;
        };
        if find.text.selection().is_none() {
            return false;
        }
        find.text.deselect();
        true
    }

    /// Runs a find step, then remembers the search and brings the match it
    /// landed on into view.
    fn run_preview_find(&mut self, step: impl FnOnce(&mut Editor)) {
        let Some(find) = &mut self.preview_find else {
            return;
        };
        step(&mut find.text);
        if !find.text.last_search().is_empty() {
            self.preview_last_search = find.text.last_search().to_string();
        }
        self.scroll_preview_to_match();
    }

    /// Scrolls the quick view so the current match shows: down or up to its
    /// row, and — not wrapping — sideways to its columns.
    fn scroll_preview_to_match(&mut self) {
        let Some((start, end)) = self
            .preview_find
            .as_ref()
            .and_then(|find| find.text.selection())
        else {
            return;
        };
        let content = preview::build_preview(self.active_pane_ref());
        let preview::PreviewContent::Text(lines) = &content else {
            return;
        };
        let width = self.preview_visible_width;
        // The find bar takes the preview's last row.
        let bar = usize::from(self.preview_find_bar_open());
        let rows = self.preview_visible_lines.saturating_sub(bar).max(1);
        let wrap = self
            .wrap_lines
            .then(|| crate::editor::wrap_width_for(width));
        let layout = crate::editor::LineLayout::new(&lines[start.line], wrap);
        let sub = layout.starts.partition_point(|&at| at <= start.col) - 1;
        let row = content.first_row_of(start.line, width, self.wrap_lines) + sub;
        if row < self.preview_scroll {
            self.preview_scroll = row;
        } else if row >= self.preview_scroll + rows {
            self.preview_scroll = row + 1 - rows;
        }
        if !self.wrap_lines {
            let from = layout.x_of(0, start.col);
            let to = layout.x_of(
                0,
                if end.line == start.line {
                    end.col
                } else {
                    start.col
                },
            );
            if from < self.preview_scroll_x {
                self.preview_scroll_x = from;
            } else if to > self.preview_scroll_x + width {
                self.preview_scroll_x = to.saturating_sub(width).min(from);
            }
        }
    }

    /// Called every loop iteration: twice a second, brings both listings up
    /// to date with the disk (see `refresh_from_disk`).
    pub fn auto_refresh(&mut self, now: Instant) {
        const EVERY: Duration = Duration::from_millis(500);
        if self
            .last_refresh_check
            .is_some_and(|at| now.duration_since(at) < EVERY)
        {
            return;
        }
        self.last_refresh_check = Some(now);
        self.refresh_from_disk();
    }

    /// Lists a pane again when its directory changed since it was listed
    /// (one look at the directory itself, nothing more, when it hasn't) —
    /// the cursor on the same name, marks that still exist kept. This goes
    /// on under dialogs, the menu and quick search too: what they act on was
    /// taken when they opened (the items to copy or delete, the file to
    /// rename), and quick search goes on from the entry the cursor is on,
    /// found again by name.
    ///
    /// A directory that's gone sends its pane up to the nearest one that
    /// isn't, with a note saying so — held back while something else is
    /// open, so popups don't pile up. Not while a dialog that works in the
    /// pane's directory when it's confirmed (MkDir, New File, a Copy/Move
    /// target typed relative to it) is open, though: that would quietly
    /// move its work up a level, so the pane waits until it closes.
    pub fn refresh_from_disk(&mut self) {
        let busy = self.something_open();
        // Save As of an untitled text names it relative to the active pane.
        let works_in_pane_dir = matches!(
            self.dialog,
            Dialog::TextInput {
                kind: TextInputKind::MkDir | TextInputKind::NewFile | TextInputKind::SaveAs,
                ..
            } | Dialog::Transfer(_)
        );
        // `pce` shows no panes, so has none to keep up to date.
        let sides: &[Side] = if self.editor_only {
            &[]
        } else {
            &[Side::Left, Side::Right]
        };
        for &side in sides {
            match self.pane_mut(side).changed_on_disk() {
                Ok(false) => {}
                // A failure is reported once: the listing is then up to
                // date with what can be seen of the directory.
                Ok(true) => {
                    if let Err(err) = self.pane_mut(side).reload_keeping_selection() {
                        self.set_error(format!("Cannot reload pane: {err}"));
                    }
                }
                Err(_) if works_in_pane_dir => {}
                Err(_) => {
                    let gone = self.pane_mut(side).shown_path();
                    if let Some(now) = self.pane_mut(side).leave_for_nearest_existing() {
                        self.pending_notice = Some(format!(
                            "{} is gone; showing {} instead",
                            gone.display(),
                            now.display()
                        ));
                    }
                }
            }
        }
        if !self.editor_only {
            self.check_git_files();
        }
        self.check_edited_file(false);
        if !busy && let Some(note) = self.pending_notice.take() {
            self.set_notice(note);
        }
        // A file changed under the quick view shows anew by itself (see
        // `preview::read_file`); a search in its old text is dropped.
        if let Some(find) = &self.preview_find {
            let same = match preview::build_preview(self.active_pane_ref()) {
                preview::PreviewContent::Text(lines) => {
                    std::sync::Arc::ptr_eq(&lines.lines, &find.source)
                        || *lines.lines == *find.source
                }
                // Being read again (the archive it's in changed): judged
                // once it's there.
                preview::PreviewContent::Loading => true,
                _ => false,
            };
            if !same {
                self.preview_find = None;
            }
        }
    }

    /// Resets the preview scroll position whenever the previewed entry has
    /// changed since the last call (any kind of selection/cwd change).
    /// Called once per input loop iteration rather than at every individual
    /// call site that can move the selection, so nothing is missed.
    pub fn sync_preview_scroll(&mut self) {
        let pane = self.active_pane_ref();
        let target = pane.preview_target();
        // A file in an archive still being read for a preview that's moved
        // on, or closed, is read no further; a diff neither.
        preview::cancel_read_unless(target.as_deref().filter(|_| self.quick_view));
        // Nor are its colours worked out (the preview asks again for the
        // one it shows).
        if !self.quick_view {
            crate::syntax::forget();
        }
        let diff = preview::diff_request(pane);
        preview::cancel_diff_unless(diff.as_ref().filter(|_| self.quick_view));
        // In the Changes view a path can have two rows (staged, and
        // changed since), each with its own diff.
        // A file in an unpushed commit: the same path in another commit
        // is another diff.
        let target = match (pane.selected_change_file(), pane.selected_commit_file()) {
            (Some((file, group)), _) => Some((file, Some(group), None)),
            (None, Some((file, commit))) => Some((file, None, Some(commit.hash.clone()))),
            (None, None) => target.map(|target| (target, None, None)),
        };
        if target != self.last_preview_target {
            self.preview_scroll = 0;
            self.preview_scroll_x = 0;
            self.preview_hex = None;
            self.preview_hex_top = 0;
            self.preview_find = None;
            self.last_preview_target = target;
        }
    }

    pub fn quit(&mut self) {
        // A copying Trash can be minutes into one big item, and killing it
        // would leave a half copy in the trash: let it finish that item
        // with its window showing what's happening, then quit (`poll_job`).
        if let Some(job) = &self.job
            && job.kind == DialogKind::TrashByCopy
        {
            job.cancel();
            self.quit_when_job_done = true;
            self.job_visible = true;
            return;
        }
        self.should_quit = true;
        self.cancel_job_and_wait();
    }

    /// On the way out: stop a running Copy/Move and wait for its worker, so
    /// it gets to remove the half-copied file instead of being killed
    /// mid-write.
    pub fn cancel_job_and_wait(&mut self) {
        if let Some(job) = self.job.take() {
            let verb = job.kind.verb();
            job.cancel();
            let outcome = job.join();
            logging::log_info(&format!(
                "{verb} cancelled on quit after {} item(s)",
                outcome.done
            ));
        }
    }

    /// Called every loop iteration: takes in each pane's finished `git
    /// status` and asks for a new one where the pane was reloaded or moved
    /// — never for `pce`, which may be git's own editor and has no panes.
    pub fn poll_git(&mut self) {
        if self.editor_only {
            return;
        }
        let enabled = self.show_git();
        let mut lost = false;
        for pane in [&mut self.left, &mut self.right] {
            lost |= pane.poll_git(enabled);
        }
        // A pane's new status is the other's too where they're in the same
        // repo (the Changes view's every couple of seconds, say): its marks
        // and branch row follow without a `git status` of its own.
        let left = self.left.git.take_fresh();
        let right = self.right.git.take_fresh();
        if let Some(fresh) = left {
            self.right.share_git(&fresh);
        }
        if let Some(fresh) = right {
            self.left.share_git(&fresh);
        }
        if lost {
            self.notice_when_free("Not a git repository".to_string());
        }
    }

    /// Whether panes show git status: the setting, where git can be run.
    pub fn show_git(&self) -> bool {
        self.git_status && self.git_available
    }

    /// Whether a `git status` is still running for either pane, or the
    /// files of a commit entered in its Changes view are being read.
    pub fn git_pending(&self) -> bool {
        [&self.left, &self.right].into_iter().any(|pane| {
            pane.git.is_pending()
                || pane
                    .changes
                    .as_ref()
                    .is_some_and(|changes| changes.is_reading_commit())
        })
    }

    /// Each pane in a repo asks git again when git's own files changed
    /// (`GitState::check_watched`) — a `git add` or a commit elsewhere —
    /// but only one of two panes in the same repo: the other takes its
    /// answer (`poll_git`).
    fn check_git_files(&mut self) {
        let mut asking: Option<PathBuf> = None;
        for pane in [&mut self.left, &mut self.right] {
            if pane.in_archive() {
                continue;
            }
            let root = pane.repo_root().map(Path::to_path_buf);
            if root.is_some() && root == asking {
                continue;
            }
            if pane.git.check_watched() {
                asking = root;
            }
        }
    }

    /// Both panes ask git again (after something outside the app, like
    /// the terminal under Ctrl+O, may have changed the repo).
    pub fn refresh_git(&mut self) {
        self.left.git.mark_dirty();
        self.right.git.mark_dirty();
    }

    /// Called every loop iteration: once the worker has finished, reports
    /// the outcome (an error popup only for real failures) and refreshes
    /// both panes.
    pub fn poll_job(&mut self) -> Result<()> {
        if !self.job.as_ref().is_some_and(Job::is_finished) {
            return Ok(());
        }
        let Some(job) = self.job.take() else {
            return Ok(());
        };
        self.job_visible = false;
        let kind = job.kind;
        let items = job.items.clone();
        let src_dir = job.src_dir.clone();
        let dest_dir = job.dest_dir.clone();
        let reveal = job.reveal.clone();
        let outcome = job.join();
        let verb_done = match kind {
            DialogKind::Move => "Moved",
            DialogKind::TrashByCopy => "Moved to trash",
            DialogKind::Extract => "Decompressed",
            _ => "Copied",
        };

        if kind == DialogKind::Pack
            && let Some((target, _)) = &reveal
        {
            self.pack_done(target, &outcome);
        } else if outcome.cancelled {
            self.set_status(format!(
                "{} cancelled after {} of {} item(s)",
                kind.verb(),
                outcome.done,
                items.len()
            ));
        } else if outcome.errors.is_empty() {
            let message = match items.as_slice() {
                [(name, _)] if kind == DialogKind::TrashByCopy => format!("{verb_done} {name}"),
                _ if kind == DialogKind::TrashByCopy => {
                    format!(
                        "{verb_done} {} items from {}",
                        outcome.done,
                        src_dir.display()
                    )
                }
                [(name, src)] => {
                    format!(
                        "{verb_done} {} to {}",
                        src.display(),
                        dest_dir.join(name).display()
                    )
                }
                _ => format!(
                    "{verb_done} {} items from {} to {}",
                    outcome.done,
                    src_dir.display(),
                    dest_dir.display()
                ),
            };
            self.set_status(message);
        } else {
            let hint = if kind == DialogKind::TrashByCopy {
                " (Shift+F8 deletes permanently instead)"
            } else {
                ""
            };
            self.set_error(format!(
                "{} failed for {} of {} item(s): {}{hint}",
                kind.verb(),
                outcome.errors.len(),
                items.len(),
                outcome.errors.join("; ")
            ));
        }
        // The edited file moved or put in the trash: the editor says so.
        if kind == DialogKind::Move {
            for (name, src) in &items {
                if !src.exists() {
                    self.edited_file_moved(src, &dest_dir.join(name));
                }
            }
        }
        self.check_edited_file(true);
        // Not `?`: a pane that can't be listed any more (its directory
        // deleted meanwhile) mustn't end the program — least of all with
        // unsaved changes in the editor.
        if let Err(err) = self.left.reload() {
            self.set_error(format!("Cannot reload left pane: {err}"));
        }
        if let Err(err) = self.right.reload() {
            self.set_error(format!("Cannot reload right pane: {err}"));
        }
        // Onto the new archive or directory, if its pane is still where it
        // was made.
        if let Some((target, side)) = reveal
            && let (Some(dir), Some(name)) = (target.parent(), target.file_name())
            && self.pane_ref(side).real_dir() == dir
            && !self.pane_ref(side).in_archive()
        {
            self.pane_mut(side).select_name(&name.to_string_lossy());
        }
        if self.quit_when_job_done {
            self.should_quit = true;
        }
        Ok(())
    }

    /// How a Pack went, on the status line (or in the error box); what it
    /// left out goes to the log.
    fn pack_done(&mut self, target: &Path, outcome: &crate::job::Outcome) {
        for note in &outcome.notes {
            logging::log_info(&format!("Compress {}: {note}", target.display()));
        }
        if outcome.cancelled {
            self.set_status(format!(
                "Compress cancelled: {} was not written",
                target.display()
            ));
        } else if !outcome.errors.is_empty() {
            self.set_error(format!(
                "Compress failed, {} was not written: {}",
                target.display(),
                outcome.errors.join("; ")
            ));
        } else {
            let left_out = match outcome.notes.len() {
                0 => String::new(),
                n => format!(" ({n} left out, see Ctrl+L)"),
            };
            self.set_status(format!(
                "Compressed {} item(s) into {}{left_out}",
                outcome.done,
                target.display()
            ));
        }
    }

    /// The archive under the active pane's cursor, indexed — at once from
    /// the cache, else on a thread of its own, the box saying "Reading
    /// archive…" until it's there (`poll_archive`) — and then gone into or
    /// extracted.
    fn load_archive(&mut self, load_for: LoadFor) -> Result<()> {
        let side = self.active;
        let Some(path) = self.active_pane_ref().selected_archive_file() else {
            return Ok(());
        };
        if let Some(archive) = crate::archive::cached(&path) {
            return self.archive_loaded(side, load_for, Ok(archive));
        }
        self.archive_generation += 1;
        let indexer = Arc::clone(&self.indexer);
        let target = path.clone();
        let indexing = Background::spawn(move |cancel| indexer(&target, cancel));
        if let Some(result) = indexing.wait(INDEX_GRACE) {
            return self.archive_loaded(side, load_for, result);
        }
        self.archive_load = Some(ArchiveLoad {
            side,
            load_for,
            dir: self.active_pane_ref().real_dir().to_path_buf(),
            path,
            generation: self.archive_generation,
            indexing,
        });
        Ok(())
    }

    /// For tests: archives indexed by `indexer` instead.
    #[cfg(test)]
    pub fn set_indexer(&mut self, indexer: Indexer) {
        self.indexer = indexer;
    }

    /// Esc while "Reading archive…" shows: the indexing is stopped and the
    /// pane stays where it is, on the archive.
    pub fn cancel_archive_load(&mut self) {
        if self.archive_load.take().is_some() {
            self.archive_generation += 1;
        }
    }

    /// An archive's index has come for Enter or Extract (see
    /// `load_archive`).
    fn archive_loaded(
        &mut self,
        side: Side,
        load_for: LoadFor,
        result: Result<Arc<Archive>>,
    ) -> Result<()> {
        let archive = match result {
            Ok(archive) => archive,
            Err(err) if err.is::<fs_ops::Cancelled>() => return Ok(()),
            Err(err) => {
                self.set_error(format!("Cannot open archive: {err:#}"));
                return Ok(());
            }
        };
        if load_for == LoadFor::Extract {
            self.extract_dialog(archive);
            return Ok(());
        }
        let skipped = archive.skipped;
        let path = archive.path.clone();
        if let Some(message) = self.pane_mut(side).enter_archive(archive)? {
            self.set_error(message);
        } else if skipped > 0 {
            self.set_status(format!(
                "{}: {skipped} entries not shown (links, devices or unsafe names)",
                path.display()
            ));
        }
        Ok(())
    }

    /// Whether anything is being read in the background that the screen
    /// is waiting for: the main loop then redraws more often.
    pub fn reading_in_background(&self) -> bool {
        self.archive_load.is_some()
            || !self.reindexing.is_empty()
            || preview::is_loading()
            || crate::syntax::is_pending()
            || self.editor.as_ref().is_some_and(Editor::syntax_pending)
    }

    /// Called every loop iteration, like `poll_job`: an archive's index
    /// that's come is put to use — or dropped, if what it was for is gone
    /// (given up, the pane elsewhere) — and archives panes are in that
    /// changed on disk start being indexed again.
    pub fn poll_archive(&mut self) -> Result<()> {
        if let Some(load) = &self.archive_load {
            let pane = self.pane_ref(load.side);
            let still_wanted = load.generation == self.archive_generation
                && matches!(&pane.location, crate::pane::Location::Dir(dir) if *dir == load.dir)
                && pane.selected_archive_file().as_ref() == Some(&load.path);
            if !still_wanted {
                self.cancel_archive_load();
            } else if let Some(result) = load.indexing.try_take()
                && let Some(load) = self.archive_load.take()
            {
                self.archive_loaded(load.side, load.load_for, result)?;
            }
        }

        for side in [Side::Left, Side::Right] {
            if let Some(path) = self.pane_mut(side).take_reindex_wanted()
                && !self.reindexing.iter().any(|(at, _)| *at == path)
            {
                let indexer = Arc::clone(&self.indexer);
                let target = path.clone();
                let indexing = Background::spawn(move |cancel| indexer(&target, cancel));
                self.reindexing.push((path, indexing));
            }
        }
        let in_archive = |pane: &Pane, path: &Path| {
            pane.archive()
                .is_some_and(|(archive, _)| archive.path == path)
        };
        // No pane in it any more: no use for its new index.
        let (left, right) = (&self.left, &self.right);
        self.reindexing
            .retain(|(path, _)| in_archive(left, path) || in_archive(right, path));
        let mut done = Vec::new();
        self.reindexing
            .retain(|(path, indexing)| match indexing.try_take() {
                Some(result) => {
                    done.push((path.clone(), result));
                    false
                }
                None => true,
            });
        for (path, result) in done {
            for side in [Side::Left, Side::Right] {
                if !in_archive(self.pane_ref(side), &path) {
                    continue;
                }
                let reloaded = match &result {
                    Ok(fresh) => self.pane_mut(side).replace_archive(Arc::clone(fresh)),
                    Err(err) if err.is::<fs_ops::Cancelled>() => Ok(()),
                    Err(err) => self
                        .pane_mut(side)
                        .leave_archive(anyhow::anyhow!("{err:#}")),
                };
                if let Err(err) = reloaded {
                    self.set_error(format!("Cannot reload pane: {err:#}"));
                }
            }
        }
        Ok(())
    }

    /// Esc, or Enter on [ Background ]: hide the progress window and let
    /// the job carry on while the panels are usable again.
    pub fn hide_job(&mut self) {
        // Waiting to quit: keep showing why nothing is happening yet.
        if !self.quit_when_job_done {
            self.job_visible = false;
        }
    }

    pub fn toggle_job_focus(&mut self) {
        self.job_cancel_focused = !self.job_cancel_focused;
    }

    /// Enter in the progress window: whichever button has focus.
    pub fn activate_job_button(&mut self) {
        if !self.job_cancel_focused {
            self.hide_job();
        } else if let Some(job) = &self.job {
            job.cancel();
        }
    }

    fn sort_active_pane(&mut self, key: SortKey) {
        if let Err(err) = self.active_pane().set_sort(key) {
            self.set_error(format!("Cannot reload pane: {err}"));
        }
    }

    /// Quick search: typing a character that no entry matches is ignored
    /// (as in Midnight Commander), so the query always points somewhere.
    pub fn quick_search_push(&mut self, c: char) {
        let Some(query) = &self.quick_search else {
            return;
        };
        let candidate = format!("{query}{c}");
        let start = self.active_pane_ref().selected;
        if let Some(idx) = self.active_pane_ref().find_match(&candidate, start, true) {
            self.active_pane().selected = idx;
            self.quick_search = Some(candidate);
        }
    }

    pub fn quick_search_backspace(&mut self) {
        if let Some(query) = &mut self.quick_search {
            query.pop();
        }
    }

    /// Up/Down during quick search: the previous/next entry that matches.
    pub fn quick_search_step(&mut self, forward: bool) {
        let Some(query) = self.quick_search.clone() else {
            return;
        };
        let pane = self.active_pane_ref();
        let len = pane.entries.len().max(1);
        let start = if forward {
            (pane.selected + 1) % len
        } else {
            (pane.selected + len - 1) % len
        };
        if let Some(idx) = pane.find_match(&query, start, forward) {
            self.active_pane().selected = idx;
        }
    }

    pub fn end_quick_search(&mut self) {
        self.quick_search = None;
    }

    /// File > Rename Selected: the marked items (two or more — one is just F2)
    /// go one name per line into a temp file that `main` opens in $EDITOR.
    fn request_bulk_rename(&mut self) {
        let pane = self.active_pane_ref();
        let names: Vec<String> = pane
            .marked_items()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        if names.len() < 2 {
            return;
        }
        if names
            .iter()
            .any(|name| name.contains('\n') || name.contains('\r'))
        {
            self.set_error(
                "Rename selected cannot handle names containing line breaks".to_string(),
            );
            return;
        }
        let dir = pane.real_dir().to_path_buf();
        let list_file = env::temp_dir().join(format!("pc-bulk-rename-{}.txt", std::process::id()));
        if let Err(err) = std::fs::write(&list_file, bulk_rename::list_text(&names)) {
            self.set_error(format!(
                "Rename selected: cannot write {}: {err}",
                list_file.display()
            ));
            return;
        }
        self.external_request = Some(ExternalRequest::RenameSelected {
            list_file,
            dir,
            names,
        });
    }

    /// After the editor closed: validate the edit and, if anything
    /// changed, ask before renaming. A failed editor (e.g. vim's `:cq`)
    /// aborts without renaming anything.
    pub fn finish_bulk_rename(
        &mut self,
        list_file: &Path,
        dir: PathBuf,
        names: &[String],
        editor_ok: bool,
    ) {
        let edited = std::fs::read_to_string(list_file);
        let _ = std::fs::remove_file(list_file);
        if !editor_ok {
            self.set_status("Rename selected aborted".to_string());
            return;
        }
        let edited = match edited {
            Ok(text) => text,
            Err(err) => {
                self.set_error(format!(
                    "Rename selected: cannot read the edited list: {err}"
                ));
                return;
            }
        };
        match bulk_rename::plan(&dir, names, &edited) {
            Err(message) => {
                self.set_error(format!("Rename selected: {message} — nothing was renamed"))
            }
            Ok(plan) if plan.renames.is_empty() => {
                self.set_status("Rename selected: no names changed".to_string());
            }
            Ok(plan) => {
                self.dialog_cancel_focused = !plan.overwrites.is_empty();
                self.dialog = Dialog::ConfirmRenameSelected { dir, plan };
            }
        }
    }

    /// Why the file list can't do `action` now, if it can't — one rule for
    /// the menu and the F-key bar (greyed out) and the keys (a note):
    ///
    /// - While the editor or the F3 quick view covers the other pane: Copy
    ///   and Move, whose target is that pane's directory, out of sight.
    /// - Inside an archive, which is read-only: everything that would
    ///   change it. F5 copies out of it.
    /// - With the other pane inside an archive: Copy and Move, which would
    ///   write into it.
    /// - In the Changes view (Ctrl+G), which lists paths across the repo,
    ///   not the directory: what works on the listing, its marks or its
    ///   sort; and from the other pane, Copy and Move into the directory it
    ///   hides.
    ///
    /// Pack and Extract write beside what they work on, in the active
    /// pane's own directory, so the other pane is no business of theirs;
    /// Pack packs only files on disk, not what's inside an archive.
    pub fn ruled_out(&self, action: Action) -> Option<String> {
        if action == Action::GitChanges && !self.git_available {
            return Some("git not found".to_string());
        }
        let targets_other_pane = matches!(action, Action::Copy | Action::Move);
        // "Compress...", as a verb.
        let verb = action.label().trim_end_matches("...");
        if (self.editor.is_some() || self.quick_view) && targets_other_pane {
            let (what, close) = if self.editor.is_some() {
                ("the editor", "the editor")
            } else {
                ("the quick view", "it")
            };
            return Some(format!(
                "{verb} needs the other pane, which {what} has: close {close} first (Esc)"
            ));
        }
        // What the editor does to its own file is no business of the panes.
        if self.editor_has_focus() {
            return None;
        }
        let changes_pane = matches!(
            action,
            Action::Rename
                | Action::RenameSelected
                | Action::Move
                | Action::MkDir
                | Action::NewFile
                | Action::Edit
                | Action::Delete
                | Action::DeletePermanently
                | Action::Extract
                | Action::Pack
        );
        if self.active_pane_ref().in_archive() && action == Action::Pack {
            return Some(
                "Compress works on files on disk: copy them out of the archive first (F5)"
                    .to_string(),
            );
        }
        if self.active_pane_ref().in_archive() && changes_pane {
            return Some(format!(
                "{verb}: the archive is read-only. F5 copies files out of it"
            ));
        }
        if self.inactive_pane_ref().in_archive() && targets_other_pane {
            return Some(format!(
                "{verb}: the other pane is inside an archive, which is read-only"
            ));
        }
        let on_listing = changes_pane
            || targets_other_pane
            || matches!(
                action,
                Action::Copy
                    | Action::SelectFile
                    | Action::SelectFiles
                    | Action::UnselectFiles
                    | Action::InvertSelection
                    | Action::QuickSearch
                    | Action::SortByName
                    | Action::SortByExtension
                    | Action::SortBySize
                    | Action::SortByDate
            );
        // F4 edits the file a row is of, while it's there; F2 stages or
        // unstages it and F8 discards it (see `stage_change`).
        let on_rows = matches!(
            action,
            Action::Edit | Action::Rename | Action::Delete | Action::DeletePermanently
        );
        if self.active_pane_ref().in_changes() && on_listing && !on_rows {
            return Some(format!(
                "{verb} works on the file list: Esc or Ctrl+G goes back to it"
            ));
        }
        if self.inactive_pane_ref().in_changes() && targets_other_pane {
            return Some(format!(
                "{verb} needs the other pane, which shows Git Changes: close them there first (Ctrl+G)"
            ));
        }
        None
    }

    /// Whether the editor is open and has the keyboard (rather than the
    /// file list beside it; see `list_focus`).
    pub fn editor_has_focus(&self) -> bool {
        self.editor.is_some() && !self.list_focus
    }

    /// Tab between the editor in its pane and the file list beside it.
    pub fn toggle_editor_focus(&mut self) {
        self.set_list_focus(!self.list_focus);
    }

    /// The keyboard to the file list beside the editor (`true`) or to the
    /// editor — by Tab or a click. A quick search on the list ends with it.
    pub fn set_list_focus(&mut self, list: bool) {
        if self.editor.is_some() && self.list_focus != list {
            self.list_focus = list;
            self.quick_search = None;
            self.reset_menu();
        }
    }

    /// The menu bar as it is now: with the Edit menu while editing (the
    /// usual one while the file list has the keyboard).
    pub fn menu_bar(&self) -> &'static [MenuCategory] {
        if self.editor_only {
            return menu::PCE_MENU_BAR;
        }
        menu::menu_bar(self.editor_has_focus())
    }

    /// The menu category whose title starts with `letter` (case
    /// insensitive), if any — used for the Alt+F/E/O/C mnemonic shortcuts.
    pub fn menu_category_for(&self, letter: char) -> Option<usize> {
        let lower = letter.to_ascii_lowercase();
        self.menu_bar()
            .iter()
            .position(|category| category.title.to_ascii_lowercase().starts_with(lower))
    }

    /// The keybinding shown beside `action` in the pulldown. While editing,
    /// Ctrl+F is the editor's Find, so the panes' Quick Search doesn't show
    /// it.
    /// Wrap Lines shows its on/off mark there instead, at the right edge
    /// like the keys.
    pub fn menu_shortcut(&self, action: Action) -> Option<&'static str> {
        if action == Action::WrapLines {
            return Some(if self.wrap_lines { "[x]" } else { "[ ]" });
        }
        if action == Action::HexView {
            return Some(if self.preview_shows_hex() {
                "[x]"
            } else {
                "[ ]"
            });
        }
        if self.editor_has_focus() && action == Action::QuickSearch {
            return None;
        }
        // There Ctrl+G is Go to line.
        if action == Action::GitChanges && self.ctrl_g_goes_to_line() {
            return None;
        }
        action.shortcut()
    }

    /// The menu bar changes as the editor opens or closes (see
    /// `menu::menu_bar`): no menu stays open across that, and nothing points
    /// into the other bar's categories or items.
    fn reset_menu(&mut self) {
        self.menu_open = false;
        self.menu_category = 0;
        self.menu_item = 0;
        self.menu_scroll = 0;
        self.menu_view.clear();
        self.menu_bar_tiles.clear();
        self.menu_item_tiles.clear();
    }

    pub fn open_menu(&mut self) {
        self.open_menu_at(0);
    }

    /// Opens the menu directly on `category` — used when clicking a menu
    /// bar label, which should jump straight to that category rather than
    /// always starting from File like `open_menu` does.
    pub fn open_menu_at(&mut self, category: usize) {
        self.menu_open = true;
        self.menu_category = category.min(self.menu_bar().len() - 1);
        self.menu_item = 0;
        self.menu_scroll = 0;
        self.menu_view.clear();
        self.snap_menu_item_to_enabled();
    }

    pub fn close_menu(&mut self) {
        self.menu_open = false;
    }

    pub fn menu_left(&mut self) {
        if self.menu_category == 0 {
            self.menu_category = self.menu_bar().len() - 1;
        } else {
            self.menu_category -= 1;
        }
        self.menu_item = 0;
        self.menu_scroll = 0;
        self.menu_view.clear();
        self.snap_menu_item_to_enabled();
    }

    pub fn menu_right(&mut self) {
        self.menu_category = (self.menu_category + 1) % self.menu_bar().len();
        self.menu_item = 0;
        self.menu_scroll = 0;
        self.menu_view.clear();
        self.snap_menu_item_to_enabled();
    }

    /// Moves `self.menu_item` to the first enabled item at or after index 0,
    /// used whenever the menu/category first opens so the selection never
    /// starts on a grayed-out entry.
    fn snap_menu_item_to_enabled(&mut self) {
        let items = self.menu_bar()[self.menu_category].items;
        if let Some(idx) = items.iter().position(|action| self.action_enabled(*action)) {
            self.menu_item = idx;
        }
    }

    /// The mouse wheel over an open dropdown taller than the screen: the
    /// view moves a row, and the selection, like a list's cursor, comes
    /// along to the nearest enabled item still in sight, so drawing (which
    /// keeps the selection in view) leaves the view where the wheel put it.
    pub fn menu_wheel(&mut self, down: bool) {
        let len = self.menu_view.len();
        let rows = self.menu_view_rows;
        if rows == 0 || len <= rows {
            return;
        }
        let first = self.menu_scroll.min(len - rows);
        let first = if down {
            (first + 1).min(len - rows)
        } else {
            first.saturating_sub(1)
        };
        self.menu_scroll = first;
        let items = self.menu_bar()[self.menu_category].items;
        let Some(at) = self.menu_view.iter().position(|&idx| idx == self.menu_item) else {
            return;
        };
        if (first..first + rows).contains(&at) {
            return;
        }
        let enabled = |&&idx: &&usize| self.action_enabled(items[idx]);
        // Off the top: the first enabled row from the top down; off the
        // bottom, the last from the bottom up. Past the view if it shows
        // none, and drawing then scrolls to that.
        let found = if at < first {
            self.menu_view[first..].iter().find(enabled)
        } else {
            self.menu_view[..first + rows].iter().rev().find(enabled)
        };
        if let Some(&idx) = found {
            self.menu_item = idx;
        }
    }

    pub fn menu_up(&mut self) {
        self.step_menu_item(false);
    }

    pub fn menu_down(&mut self) {
        self.step_menu_item(true);
    }

    /// Moves the selection one step up/down, skipping grayed-out (disabled)
    /// items so the cursor can never land on one. If every item in the
    /// category were disabled this would just leave the selection as-is,
    /// but MkDir/New File are always enabled so that can't happen in
    /// practice.
    fn step_menu_item(&mut self, forward: bool) {
        let items = self.menu_bar()[self.menu_category].items;
        let len = items.len();
        if len == 0 {
            return;
        }
        let mut idx = self.menu_item;
        for _ in 0..len {
            idx = if forward {
                (idx + 1) % len
            } else if idx == 0 {
                len - 1
            } else {
                idx - 1
            };
            if self.action_enabled(items[idx]) {
                self.menu_item = idx;
                return;
            }
        }
    }

    pub fn confirm_menu_selection(&mut self) -> Result<()> {
        let action = self.menu_bar()[self.menu_category].items[self.menu_item];
        self.menu_open = false;
        self.run_action(action)
    }

    pub fn run_action(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Open => self.open_selected()?,
            Action::Rename if self.editor_has_focus() => self.request_rename_edited_file(),
            // A row of the Changes view, beside the editor or not.
            Action::Edit if !self.editor_has_focus() && self.active_pane_ref().in_changes() => {
                self.edit_change()
            }
            // The file list has the keyboard beside the editor: F3 closes
            // the editor for the quick view, F4 opens (or goes back to) the
            // file under the cursor, and Copy/Move, whose target is the
            // other pane, wait for the editor to close.
            Action::View if self.editor.is_some() => self.quick_view_from_list(),
            Action::Edit if self.editor.is_some() => self.edit_from_list(),
            _ if let Some(note) = self.ruled_out(action) => self.set_notice(note),
            Action::Rename if self.active_pane_ref().in_changes() => self.stage_change(),
            Action::Delete | Action::DeletePermanently if self.active_pane_ref().in_changes() => {
                self.request_discard(action == Action::DeletePermanently)
            }
            Action::Rename => self.request_rename(),
            Action::Copy => self.request_copy(),
            Action::Move => self.request_move(),
            Action::Extract => self.request_extract(),
            Action::Pack => self.request_pack(),
            Action::Delete => {
                let kind = self.delete_kind_in(self.active_pane_ref().real_dir(), false);
                self.request_delete(kind);
            }
            Action::DeletePermanently => self.request_delete(DialogKind::Delete),
            Action::MkDir => self.request_mkdir(),
            Action::NewFile => self.request_new_file(),
            Action::View => self.view_selected(),
            Action::Edit if self.builtin_editor => self.open_editor(),
            Action::Edit => self.request_external(ExternalRequest::Edit, "edit"),
            Action::Save => {
                self.save_editor();
            }
            Action::SaveAs => self.open_save_as(None),
            Action::OpenEditor => self.edit_untitled(),
            Action::Close => self.close_editor(),
            Action::WrapLines => self.toggle_wrap_lines(),
            Action::HexView => self.toggle_preview_hex(),
            Action::EqualPanes => self.set_split(EQUAL_SPLIT),
            Action::SelectAll => self.apply_to_editor(EditorCommand::SelectAll),
            Action::Find => self.apply_to_editor(EditorCommand::Find),
            Action::FindNext => self.apply_to_editor(EditorCommand::FindNext),
            Action::Help => {
                self.help_open = true;
                self.help_page = 0;
            }
            Action::ShowTerminal => self.request_reveal_terminal(),
            Action::ShowLogs => self.logs_open = true,
            Action::About => self.about_open = true,
            Action::GitChanges => self.toggle_changes(),
            Action::QuickSearch => {
                self.quick_search = Some(String::new());
            }
            Action::SortByName => self.sort_active_pane(SortKey::Name),
            Action::SortByExtension => self.sort_active_pane(SortKey::Extension),
            Action::SortBySize => self.sort_active_pane(SortKey::Size),
            Action::SortByDate => self.sort_active_pane(SortKey::Modified),
            Action::ShowProgress => {
                if self.job.is_some() {
                    self.job_visible = true;
                    self.job_cancel_focused = false;
                }
            }
            Action::RenameSelected => self.request_bulk_rename(),
            Action::Separator => {}
            Action::SelectFile => self.active_pane().toggle_mark_selected(),
            Action::SelectFiles => self.request_select_files(TextInputKind::SelectFiles),
            Action::UnselectFiles => self.request_select_files(TextInputKind::UnselectFiles),
            Action::InvertSelection => {
                let marked = self.active_pane().invert_marks();
                self.set_status(format!("{marked} file(s) selected"));
            }
            Action::Quit if self.editor.as_ref().is_some_and(Editor::is_modified) => {
                self.dialog = Dialog::UnsavedChanges {
                    quit_after: true,
                    focused: 0,
                };
            }
            // `pce` quits as an editor does, without "Really quit?".
            Action::Quit if self.editor_only => self.quit(),
            Action::Quit => {
                self.dialog = Dialog::ConfirmQuit;
                self.dialog_cancel_focused = false;
            }
            Action::Settings => {
                let original = SettingItem::ALL
                    .iter()
                    .map(|item| self.setting_value(*item))
                    .collect();
                self.dialog = Dialog::Settings {
                    selected: 0,
                    original,
                };
            }
        }
        Ok(())
    }

    pub fn dialog_is_settings(&self) -> bool {
        matches!(self.dialog, Dialog::Settings { .. })
    }

    /// Where "Full info / Minimum info" stands: `Some(true)` with the whole
    /// group at Full, `Some(false)` at Minimum, `None` when mixed. A switch
    /// that can't be changed now (git status without git) isn't counted.
    pub fn info_preset(&self) -> Option<bool> {
        let mut members = INFO_PRESET_GROUP
            .iter()
            .filter(|(item, _)| !self.setting_disabled(*item))
            .map(|&(item, full)| self.setting_value(item) == full);
        let first = members.next()?;
        members.all(|full| full == first).then_some(first)
    }

    /// For the preset, whether it stands at Full (so Space from a mixed
    /// group goes to Full).
    pub fn setting_value(&self, item: SettingItem) -> bool {
        match item {
            SettingItem::InfoPreset => self.info_preset() == Some(true),
            SettingItem::WaitAfterShellCommand => self.wait_after_shell_command,
            // Both panes are always kept in sync, so either one reflects
            // the current value.
            SettingItem::HideHiddenFiles => self.left.hide_hidden,
            SettingItem::InternalPreview => self.internal_preview,
            SettingItem::BuiltinEditor => self.builtin_editor,
            SettingItem::EditorFocusMode => self.editor_focus_mode,
            SettingItem::MouseCapture => self.mouse_capture,
            SettingItem::ClassicStyle => self.classic_style,
            SettingItem::StartLeftInCwd => self.start_left_in_cwd,
            SettingItem::PaneTotals => self.pane_totals,
            SettingItem::UseTrash => self.use_trash,
            SettingItem::ColumnHeaders => self.column_headers,
            SettingItem::GitStatus => self.git_status,
            SettingItem::SyntaxHighlight => self.syntax_highlight,
            SettingItem::LineNumbers => self.line_numbers,
            SettingItem::ShadedGutter => self.shaded_gutter,
            SettingItem::ReadableDiffs => self.readable_diffs,
        }
    }

    fn set_setting_value(&mut self, item: SettingItem, value: bool) {
        match item {
            SettingItem::InfoPreset => {
                for (member, full) in INFO_PRESET_GROUP {
                    if !self.setting_disabled(member) {
                        self.set_setting_value(member, if value { full } else { !full });
                    }
                }
            }
            SettingItem::WaitAfterShellCommand => self.wait_after_shell_command = value,
            SettingItem::MouseCapture => self.mouse_capture = value,
            SettingItem::ClassicStyle => self.classic_style = value,
            SettingItem::StartLeftInCwd => self.start_left_in_cwd = value,
            SettingItem::PaneTotals => self.pane_totals = value,
            SettingItem::UseTrash => self.use_trash = value,
            SettingItem::ColumnHeaders => self.column_headers = value,
            // `poll_git` drops or asks for the status from here on.
            SettingItem::GitStatus => self.git_status = value,
            SettingItem::SyntaxHighlight => self.syntax_highlight = value,
            SettingItem::LineNumbers => self.line_numbers = value,
            SettingItem::ShadedGutter => self.shaded_gutter = value,
            // The view follows a change made here, not one merely kept as
            // it was (Esc in Settings puts back every switch).
            SettingItem::ReadableDiffs => {
                if value != self.readable_diffs {
                    self.readable_diffs = value;
                    self.set_readable_diff(value);
                }
            }
            SettingItem::HideHiddenFiles => {
                self.left.hide_hidden = value;
                self.right.hide_hidden = value;
                if let Err(err) = self.left.reload() {
                    self.set_error(format!("Cannot reload left pane: {err}"));
                }
                if let Err(err) = self.right.reload() {
                    self.set_error(format!("Cannot reload right pane: {err}"));
                }
            }
            SettingItem::InternalPreview => self.internal_preview = value,
            SettingItem::BuiltinEditor => self.builtin_editor = value,
            SettingItem::EditorFocusMode => self.editor_focus_mode = value,
        }
    }

    fn persist_settings(&self) {
        let mut pairs: Vec<(&str, bool)> = SettingItem::ALL
            .iter()
            .filter(|item| **item != SettingItem::InfoPreset)
            .map(|item| (item.key(), self.setting_value(*item)))
            .collect();
        pairs.push((WRAP_LINES_KEY, self.wrap_lines));
        // Kept by a build that doesn't offer it, for one that does.
        if !crate::syntax::AVAILABLE {
            pairs.push((SettingItem::SyntaxHighlight.key(), self.syntax_highlight));
        }
        state::save_settings(&pairs);
    }

    pub fn settings_move_up(&mut self) {
        if let Dialog::Settings { selected, .. } = &mut self.dialog {
            *selected = if *selected == 0 {
                SettingItem::ALL.len() - 1
            } else {
                *selected - 1
            };
        }
    }

    pub fn settings_move_down(&mut self) {
        if let Dialog::Settings { selected, .. } = &mut self.dialog {
            *selected = (*selected + 1) % SettingItem::ALL.len();
        }
    }

    /// Whether a switch can't be changed now: git status without git.
    pub fn setting_disabled(&self, item: SettingItem) -> bool {
        match item {
            SettingItem::GitStatus => !self.git_available,
            // Only a look for the numbers: nothing to choose without them.
            SettingItem::ShadedGutter => !self.line_numbers,
            _ => false,
        }
    }

    /// Toggles the selected switch in memory only — not persisted until
    /// `settings_save`, so `settings_cancel` can still revert it.
    pub fn settings_toggle_selected(&mut self) {
        if let Dialog::Settings { selected, .. } = &self.dialog {
            let item = SettingItem::ALL[*selected];
            if self.setting_disabled(item) {
                return;
            }
            let value = self.setting_value(item);
            self.set_setting_value(item, !value);
        }
    }

    /// Left/Right arrows: snap the selected switch to its left or right
    /// side directly (whichever value that side stands for, see
    /// `SettingItem::sides`), rather than toggling — pressing the arrow for
    /// the side that's already active is a no-op.
    pub fn settings_select_left(&mut self) {
        self.settings_select_side(0);
    }

    pub fn settings_select_right(&mut self) {
        self.settings_select_side(1);
    }

    fn settings_select_side(&mut self, side: usize) {
        if let Dialog::Settings { selected, .. } = &self.dialog {
            let item = SettingItem::ALL[*selected];
            if self.setting_disabled(item) {
                return;
            }
            self.set_setting_value(item, item.sides()[side].1);
        }
    }

    /// Enter: persists whatever the checkboxes currently show and closes.
    pub fn settings_save(&mut self) {
        self.persist_settings();
        self.dialog = Dialog::None;
    }

    /// Esc/F9: reverts every setting to what it was when the dialog opened,
    /// discarding any toggles made in this session, then closes.
    pub fn settings_cancel(&mut self) {
        let Dialog::Settings { original, .. } = &self.dialog else {
            self.dialog = Dialog::None;
            return;
        };
        let original = original.clone();
        self.dialog = Dialog::None;
        // The preset is put back by its group's own values.
        for (item, value) in SettingItem::ALL.iter().zip(original.iter()) {
            if *item != SettingItem::InfoPreset {
                self.set_setting_value(*item, *value);
            }
        }
    }

    /// Enter: opens the selected directory; for a known media file (image,
    /// PDF, audio, video, HTML), hands it to the desktop's default viewer
    /// (`xdg-open`, `open` on macOS, or Explorer on Windows) — except an
    /// image on a bare Linux console, which PC shows itself (`tty_image`),
    /// as there's no desktop there; for any other file with the executable
    /// permission bit set, runs it exactly as if its name had been typed on
    /// the command line (`./name`, or just `name` on Windows, which has no
    /// such convention). Media go first because some filesystems (vfat,
    /// exFAT, NTFS mounts) mark every file executable. Any other text file
    /// opens in the editor, as F4 (see `opens_in_editor`); anything else
    /// does nothing.
    pub fn open_selected(&mut self) -> Result<()> {
        if self.active_pane_ref().in_changes() {
            self.go_to_change();
            return Ok(());
        }
        if self.show_image_on_console() {
            return Ok(());
        }
        // Before the executable check: some filesystems mark every file
        // executable.
        if self.active_pane_ref().selected_archive_file().is_some() {
            return self.load_archive(LoadFor::Enter);
        }
        let pane = self.active_pane_ref();
        if pane.in_archive()
            && let Some(entry) = pane.selected_entry()
            && !entry.is_dir
        {
            if crate::archive::format_of(&entry.name).is_some() {
                self.set_notice(
                    "An archive inside an archive: copy it out first (F5) to open it".to_string(),
                );
            }
            return Ok(());
        }

        // A single compressed file is no archive to go into, though it looks
        // like one: say what does show it. Before the executable check, as
        // for archives — running `./data.json.xz` never makes sense.
        if preview::compressed_kind(pane).is_some()
            && let Some(entry) = pane.selected_entry()
        {
            self.set_notice(format!(
                "{} is a single compressed file: F3 views it, File > Decompress unpacks it",
                entry.name
            ));
            return Ok(());
        }

        if let Some(entry) = pane.selected_entry()
            && !entry.is_dir
            && is_media_file(&entry.name)
            && let Some(path) = pane.selected_path()
        {
            self.open_externally(&path);
            return Ok(());
        }

        if let Some(entry) = pane.selected_entry()
            && entry.is_executable
        {
            let command = if cfg!(windows) {
                format!("\"{}\"", entry.name)
            } else {
                format!("./{}", shell_words::quote(&entry.name))
            };
            self.external_request = Some(ExternalRequest::Shell {
                command,
                cwd: pane.real_dir().to_path_buf(),
            });
            return Ok(());
        }

        // A text file: into the editor, as F4.
        if self.opens_in_editor(false) {
            return self.run_action(Action::Edit);
        }

        if let Some(message) = self.active_pane().enter_selected()? {
            self.set_error(message);
        }
        Ok(())
    }

    /// A click on the path in `side`'s title: that path to the clipboard —
    /// inside an archive as the title has it (`foo.zip/sub`), in the
    /// Changes view the repository's root.
    pub fn copy_title_path(&mut self, side: Side) {
        let pane = self.pane_ref(side);
        let path = if pane.in_changes() {
            match pane.git.view.as_ref() {
                Some(view) => view.status.root.clone(),
                None => return,
            }
        } else {
            pane.shown_path()
        };
        self.copy_path(&path);
    }

    /// `path` to the clipboard, and a flash saying so.
    fn copy_path(&mut self, path: &Path) {
        let text = path.to_string_lossy().into_owned();
        self.flash(format!("Copied: {text}"));
        self.clipboard.copy(text);
    }

    /// A click on the path in the quick view's title: the full path of the
    /// file shown (the one a diff in the Changes view is of, too).
    pub fn copy_preview_title_path(&mut self) {
        let path = self.active_pane_ref().preview_title();
        self.copy_path(&path);
    }

    /// A click on the path in the editor's title: the edited file's full
    /// path. An untitled text has none yet: nothing to copy.
    pub fn copy_editor_title_path(&mut self) {
        let Some(editor) = self.editor.as_ref().filter(|editor| !editor.untitled) else {
            return;
        };
        let path = std::path::absolute(&editor.path).unwrap_or_else(|_| editor.path.clone());
        self.copy_path(&path);
    }

    /// Whether opening the entry under the cursor means editing it, as F4
    /// does: a text file the editor takes, on disk, not in the Changes view
    /// and not a directory, archive, compressed file or medium. A program
    /// only with `scripts_too` (a double click; Enter runs it) — and then
    /// only a text one (`build.sh`, or any file on a filesystem that marks
    /// all executable), a binary one being run.
    pub fn opens_in_editor(&self, scripts_too: bool) -> bool {
        self.edit_candidate(scripts_too)
            .is_some_and(|path| Editor::read(&path).is_ok())
    }

    /// `opens_in_editor` but for reading the file: the path of the entry
    /// under the cursor if it's the kind that opens for editing.
    fn edit_candidate(&self, scripts_too: bool) -> Option<PathBuf> {
        let pane = self.active_pane_ref();
        let candidate = !pane.in_changes()
            && !pane.in_archive()
            && pane.selected_archive_file().is_none()
            && preview::compressed_kind(pane).is_none()
            && pane.selected_entry().is_some_and(|entry| {
                entry.name != ".."
                    && !entry.is_dir
                    && (scripts_too || !entry.is_executable)
                    && !is_media_file(&entry.name)
            });
        candidate.then(|| pane.selected_path()).flatten()
    }

    /// Whether the editor takes the file at `path` (`Editor::read`), as
    /// remembered in `reads_as_text` while the file stays as it was.
    fn reads_as_text(&self, path: &Path) -> bool {
        let meta = std::fs::metadata(path).ok();
        let key = (
            path.to_path_buf(),
            meta.as_ref().and_then(|meta| meta.modified().ok()),
            meta.as_ref().map_or(0, std::fs::Metadata::len),
        );
        let mut cache = self.reads_as_text.borrow_mut();
        if let Some((known, answer)) = cache.as_ref()
            && *known == key
        {
            return *answer;
        }
        let answer = Editor::read(path).is_ok();
        *cache = Some((key, answer));
        answer
    }

    /// A double click on a row of the listing: a text file opens for
    /// editing, as F4 does, a text script too; anything else (a directory,
    /// an archive, a binary program, a picture, a binary file, a file in an
    /// archive) is opened as Enter opens it.
    pub fn open_clicked(&mut self) -> Result<()> {
        if self.opens_in_editor(true) {
            return self.run_action(Action::Edit);
        }
        self.open_selected()
    }

    /// Spawns the desktop's default viewer on `path` without waiting for it
    /// — a GUI viewer can stay open indefinitely, and PC shouldn't block
    /// (or need its terminal suspended) while the user looks at it. Its
    /// stdio is discarded so any stray output from it can't corrupt our
    /// screen, since we're not suspending the alternate screen for this.
    fn open_externally(&mut self, path: &Path) {
        // `xdg-open`/`open` are real executables we can spawn directly;
        // Windows has no such standalone program (`start` is a cmd.exe
        // builtin, fiddly to invoke correctly), so Explorer is used
        // instead — handed a file path, it opens it with the associated
        // default app, the same as double-clicking it.
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else if cfg!(windows) {
            "explorer"
        } else {
            "xdg-open"
        };
        match Command::new(opener)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => self.background_children.push(child),
            Err(err) => self.set_error(format!("Failed to launch {opener}: {err}")),
        }
    }

    /// Reaps any detached external viewers that have exited, so they don't
    /// pile up as zombie processes. Cheap to call every loop iteration —
    /// `try_wait` never blocks.
    pub fn reap_finished_children(&mut self) {
        self.background_children
            .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
    }

    /// F2: on Linux, renaming *is* moving (both go through the same
    /// `rename(2)` syscall), so this just opens a text prompt pre-filled
    /// with the current name and reuses `fs_ops::move_path` within the same
    /// directory.
    fn request_rename(&mut self) {
        let pane = self.active_pane();
        let Some(entry) = pane.selected_entry() else {
            return;
        };
        let name = entry.name.clone();
        let Some(src) = pane.selected_path() else {
            return;
        };
        self.dialog = Dialog::Rename {
            field: TextField::new(name),
            editing: true,
            src,
        };
        self.dialog_cancel_focused = false;
    }

    /// F2 while editing: the usual Rename dialog, for the file being edited
    /// (whatever the panes show). The editor goes on with the renamed file —
    /// its text, cursor, undo and unsaved changes as they were; nothing is
    /// saved.
    fn request_rename_edited_file(&mut self) {
        let Some(editor) = &self.editor else {
            return;
        };
        // No file to rename yet: naming it is saving it.
        if editor.untitled {
            self.open_save_as(None);
            return;
        }
        self.dialog = Dialog::Rename {
            field: TextField::new(editor.file_name()),
            editing: true,
            src: editor.path.clone(),
        };
        self.dialog_cancel_focused = false;
        self.renaming_edited_file = true;
    }

    /// The F-key bar while editing, where it shows (the editor in a pane):
    /// each key's label and whether it does anything there. F3 is Find
    /// Next and F4 full screen, so they're labeled that way; the panes'
    /// own F5–F8 are shown dimmed.
    pub fn editor_fn_key(&self, key: &menu::FnKey) -> (&'static str, bool) {
        match key.action {
            // Only with something to look for (Ctrl+F alone starts that).
            Some(Action::View) => (
                "Next",
                self.editor.as_ref().is_some_and(Editor::can_find_next),
            ),
            Some(Action::Edit) => ("Full", true),
            Some(Action::Copy | Action::Move | Action::MkDir | Action::Delete) => {
                (key.label, false)
            }
            _ => (key.label, true),
        }
    }

    /// A click on an F-key tile while editing: what that key does in the
    /// editor, or nothing for a dimmed one.
    pub fn click_editor_fn_key(&mut self, action: Option<Action>) -> Result<()> {
        let command = match action {
            None => EditorCommand::Menu(None),
            Some(Action::Help) => EditorCommand::Help,
            Some(Action::Rename) => EditorCommand::Rename,
            Some(Action::View) => EditorCommand::FindNext,
            Some(Action::Edit) => EditorCommand::ToggleFullScreen,
            Some(Action::Quit) => EditorCommand::Quit,
            Some(_) => return Ok(()),
        };
        self.run_editor_command(command)
    }

    /// After a rename: a pane whose cursor was on the renamed entry
    /// (`was_on`, left and right) keeps it there under the new name. The
    /// edited file renamed with F2 from the editor itself is followed there;
    /// renamed from the list beside it, it isn't — Save then asks where to
    /// save, suggesting the new name (see `save_editor`).
    fn after_rename(&mut self, src: &Path, dest: &Path, was_on: [bool; 2]) {
        if let Some(name) = dest.file_name() {
            let name = name.to_string_lossy();
            for (side, was_on) in [Side::Left, Side::Right].into_iter().zip(was_on) {
                if was_on {
                    self.pane_mut(side).select_name(&name);
                }
            }
        }
        if std::mem::take(&mut self.renaming_edited_file) {
            if let Some(editor) = &mut self.editor
                && editor.path == src
            {
                editor.path = dest.to_path_buf();
                editor.disk_id = fs_ops::file_identity(dest);
            }
        } else {
            self.edited_file_moved(src, dest);
        }
    }

    /// The edited file (or a directory it's in) was renamed or moved from
    /// `src` to `dest` in the app: noted, for Save to suggest it.
    fn edited_file_moved(&mut self, src: &Path, dest: &Path) {
        if let Some(editor) = &self.editor
            && let Ok(rest) = editor.path.strip_prefix(src)
        {
            self.watch.moved_to = Some(if rest.as_os_str().is_empty() {
                dest.to_path_buf()
            } else {
                dest.join(rest)
            });
            self.check_edited_file(true);
        }
    }

    /// Whether a popup, the menu or a quick search is up, which a note
    /// shouldn't land on top of (see `notice_when_free`).
    fn something_open(&self) -> bool {
        self.archive_load.is_some()
            || self.menu_open
            || self.quick_search.is_some()
            || self.error_dialog.is_some()
            || !matches!(self.dialog, Dialog::None)
    }

    /// A note now, or once whatever's open has closed.
    fn notice_when_free(&mut self, note: String) {
        if self.something_open() {
            self.pending_notice = Some(note);
        } else {
            self.set_notice(note);
        }
    }

    /// The edited file isn't where it was (renamed, moved, deleted — here
    /// or by another program — or replaced by another file): the editor
    /// keeps its text and its old name, says so once, and Save asks for a
    /// name. Gone without a trace — no new name for it known, or that gone
    /// too — the text counts as unsaved, so closing asks first; that's
    /// checked on every look, after the note too. One look at the file,
    /// cheap enough for every refresh. Unless `certain` (the app itself
    /// just moved or deleted it), a file missing once is looked at again
    /// before it counts as gone: some programs save by deleting the file
    /// and writing it anew.
    fn check_edited_file(&mut self, certain: bool) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.untitled || editor.new_file {
            return;
        }
        let what = match std::fs::metadata(&editor.path) {
            Ok(meta) => {
                self.watch.missing_once = false;
                let now = fs_ops::identity_of(&meta);
                // Without a remembered identity (opened before it could be
                // told), only its being gone is noticed.
                if editor.disk_id.is_none_or(|was| was.same_file(&now)) {
                    return;
                }
                "was replaced on disk".to_string()
            }
            Err(_) => {
                if !certain && !std::mem::replace(&mut self.watch.missing_once, true) {
                    return;
                }
                let elsewhere = self.watch.moved_to.as_ref().is_some_and(|to| to.exists());
                if !elsewhere {
                    editor.mark_unsaved();
                }
                match &self.watch.moved_to {
                    Some(to) => format!("was renamed to {}", to.display()),
                    None => "was renamed or deleted".to_string(),
                }
            }
        };
        if std::mem::replace(&mut self.watch.noted, true) {
            return;
        }
        let name = editor.file_name();
        self.notice_when_free(format!("\"{name}\" {what}: Save will ask for a name"));
    }

    /// F3 with the file list's keyboard beside the editor: the editor makes
    /// way for the quick view of the file under the cursor — after asking
    /// about unsaved changes.
    fn quick_view_from_list(&mut self) {
        if self.editor.as_ref().is_some_and(Editor::is_modified) {
            self.ask_before_leaving(AfterPrompt::QuickView);
            return;
        }
        self.leave_for_quick_view();
    }

    fn leave_for_quick_view(&mut self) {
        self.drop_editor();
        if self.has_preview_subject() {
            self.quick_view = true;
            self.preview_focus = false;
            self.preview_scroll = 0;
            self.preview_scroll_x = 0;
            self.preview_hex = None;
            self.preview_hex_top = 0;
        }
    }

    /// The unsaved-changes prompt, with what to do once it's answered.
    fn ask_before_leaving(&mut self, then: AfterPrompt) {
        self.after_prompt = Some(then);
        self.dialog = Dialog::UnsavedChanges {
            quit_after: false,
            focused: 0,
        };
    }

    /// F4 with the file list's keyboard beside the editor: on the edited
    /// file, back to the editor; on another one, that file in the editor
    /// instead (asking first about unsaved changes).
    fn edit_from_list(&mut self) {
        let pane = self.active_pane_ref();
        let Some(entry) = pane.selected_entry() else {
            return;
        };
        if entry.is_dir {
            self.set_status("Cannot edit a directory".to_string());
            return;
        }
        let Some(path) = pane.selected_path() else {
            return;
        };
        // The same file however its path is spelled (a link, `/var` and
        // `/private/var` on macOS, a short name on Windows).
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.path == path || fs_ops::is_same_path(&editor.path, &path))
        {
            self.list_focus = false;
            return;
        }
        // The External editor setting holds for the list too: $EDITOR gets
        // the file, and the built-in editor (and its text) stays as it is.
        if !self.builtin_editor {
            self.request_external(ExternalRequest::Edit, "edit");
            return;
        }
        self.edit_path(path);
    }

    /// `path` in the built-in editor. With another file already being
    /// edited, that one makes way, after asking about its unsaved changes —
    /// but only once the new one has opened: a file the editor won't take
    /// (binary, too big, ...) says so, and the one being edited stays.
    fn edit_path(&mut self, path: PathBuf) {
        let editor = match Editor::open(&path) {
            Ok(editor) => editor,
            Err(message) => {
                self.set_error(message);
                return;
            }
        };
        if self.editor.as_ref().is_some_and(Editor::is_modified) {
            self.ask_before_leaving(AfterPrompt::Edit(Box::new(editor)));
            return;
        }
        self.install_editor(editor);
    }

    /// Command > Open Editor: the built-in editor (whatever the setting) on
    /// no file at all, "Untitled", in the other pane like F4. A file being
    /// edited makes way, after asking about its unsaved changes.
    fn edit_untitled(&mut self) {
        if self.editor.as_ref().is_some_and(Editor::is_modified) {
            self.ask_before_leaving(AfterPrompt::Untitled);
            return;
        }
        self.install_editor(Editor::untitled());
    }

    /// `editor` takes the other pane (or the place of the editor there,
    /// keeping its full screen and what to go back to on closing), with the
    /// keyboard.
    fn install_editor(&mut self, mut editor: Editor) {
        editor.set_wrap(self.wrap_lines);
        match &self.editor {
            Some(old) => editor.full_screen = old.full_screen,
            None => {
                self.view_before_editor = Some(ViewBeforeEditor {
                    quick_view: self.quick_view,
                    preview_focus: self.preview_focus,
                    preview_scroll: self.preview_scroll,
                    preview_scroll_x: self.preview_scroll_x,
                    wrap_lines: self.wrap_lines,
                });
                self.quick_view = false;
                self.preview_focus = false;
                self.preview_find = None;
            }
        }
        self.editor = Some(editor);
        self.list_focus = false;
        self.watch = EditedFileWatch::default();
        self.reset_menu();
    }

    fn request_copy(&mut self) {
        self.request_transfer(DialogKind::Copy);
    }

    fn request_move(&mut self) {
        self.request_transfer(DialogKind::Move);
    }

    fn request_transfer(&mut self, kind: DialogKind) {
        if self.job.is_some() {
            self.set_error("Another copy/move is still running (Ctrl+B shows it)".to_string());
            return;
        }
        let pane = self.active_pane();
        // Out of an archive: what's marked or under the cursor, copied out
        // of it by the job.
        let from = pane
            .archive()
            .map(|(archive, _)| std::sync::Arc::clone(archive));
        let items = if from.is_some() {
            pane.archive_items()
        } else {
            pane.marked_items()
        };
        let items = if items.is_empty() {
            let Some(src) = pane.selected_path() else {
                return;
            };
            let Some(entry) = pane.selected_entry() else {
                return;
            };
            vec![(entry.name.clone(), src)]
        } else {
            items
        };
        let dest_dir = self.inactive_pane_ref().real_dir().to_path_buf();
        let mut transfer = Transfer::new(kind, items, dest_dir);
        transfer.from = from;
        self.dialog = Dialog::Transfer(transfer);
        self.dialog_cancel_focused = !kind.default_yes();
    }

    /// File > Extract: the whole archive under the cursor beside it, in a
    /// directory named after it (`foo.tar.gz` → `foo/`), or as the one
    /// directory or file it holds, if that's all there is — through the Copy
    /// dialog, so the target can be changed and nothing is overwritten
    /// unasked.
    fn request_extract(&mut self) {
        if self.job.is_some() {
            self.set_error("Another copy/move is still running (Ctrl+B shows it)".to_string());
            return;
        }
        if let Some((kind, name, src)) = self.selected_compressed_file() {
            // Beside it, as an archive is.
            let dest_dir = self.active_pane_ref().real_dir().to_path_buf();
            let mut transfer = Transfer::new(DialogKind::Extract, vec![(name, src)], dest_dir);
            transfer.compressed = Some(kind);
            self.dialog = Dialog::Transfer(transfer);
            self.dialog_cancel_focused = false;
            return;
        }
        if self.active_pane_ref().selected_archive_file().is_some()
            && let Err(err) = self.load_archive(LoadFor::Extract)
        {
            self.set_error(format!("{err:#}"));
        }
    }

    /// The single compressed file on disk under the cursor, for File >
    /// Decompress: its kind, the name it decompresses to (`data.json` for
    /// `data.json.xz`) and its path. Not in an archive or the Changes view,
    /// and unlike `preview::compressed_kind` also a file git shows a diff of.
    fn selected_compressed_file(&self) -> Option<(crate::archive::Compressed, String, PathBuf)> {
        let pane = self.active_pane_ref();
        if pane.in_archive() || pane.in_changes() {
            return None;
        }
        let entry = pane.selected_entry().filter(|entry| !entry.is_dir)?;
        let (kind, name) = crate::archive::compressed_of(&entry.name)?;
        Some((kind, name.to_string(), pane.selected_path()?))
    }

    /// The Copy dialog for all of `archive`, once it's indexed.
    fn extract_dialog(&mut self, archive: Arc<Archive>) {
        let path = archive.path.clone();
        let name = path
            .file_name()
            .map(|name| crate::archive::extract_dir_name(&name.to_string_lossy()))
            .unwrap_or_default();
        // An archive of one directory or file (as Pack makes of one) gives
        // just that, not a directory more around it. Otherwise the archive's
        // own path stands for all of it (see `Archive::inner_of`).
        let top: Vec<_> = archive.list("").map(Iterator::collect).unwrap_or_default();
        let items = match top.as_slice() {
            [only] => vec![(
                only.name().to_string(),
                crate::archive::join_path(&path, only.name()),
            )],
            _ => vec![(name, path)],
        };
        let dest_dir = self.active_pane_ref().real_dir().to_path_buf();
        let mut transfer = Transfer::new(DialogKind::Extract, items, dest_dir);
        transfer.from = Some(archive);
        self.dialog = Dialog::Transfer(transfer);
        self.dialog_cancel_focused = false;
    }

    /// File > Pack...: the marked entries, or the one under the cursor,
    /// into a new archive beside them, in the same directory — named after
    /// that one entry, or the directory of several.
    fn request_pack(&mut self) {
        if self.job.is_some() {
            self.set_error("Another operation is still running (Ctrl+B shows it)".to_string());
            return;
        }
        let pane = self.active_pane_ref();
        let mut items = pane.marked_items();
        if items.is_empty()
            && let (Some(entry), Some(src)) = (pane.selected_entry(), pane.selected_path())
        {
            items.push((entry.name.clone(), src));
        }
        let base = match items.as_slice() {
            [] => return,
            [(name, _)] => name.clone(),
            _ => pane.real_dir().file_name().map_or_else(
                || "archive".to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
        };
        let dest_dir = pane.real_dir().to_path_buf();
        self.dialog = Dialog::Pack(PackDialog::new(items, dest_dir, &base, self.pack_format));
        self.dialog_cancel_focused = false;
    }

    /// Up/Down/Left/Right in the Pack dialog, which has a row more than
    /// the others: the name, the format (Left/Right pick it) and the
    /// buttons. Returns whether the key was taken; the rest go as in any
    /// dialog with a field.
    pub fn pack_dialog_key(&mut self, code: KeyCode) -> bool {
        let Dialog::Pack(pack) = &mut self.dialog else {
            return false;
        };
        // Asking about the name taken, there's no format row.
        let rows = !pack.overwrite;
        match code {
            KeyCode::Up if pack.editing => {}
            KeyCode::Up if pack.on_format || !rows => {
                pack.on_format = false;
                pack.editing = true;
            }
            KeyCode::Up => pack.on_format = true,
            KeyCode::Down if pack.editing && rows => {
                pack.editing = false;
                pack.on_format = true;
            }
            KeyCode::Down => {
                pack.editing = false;
                pack.on_format = false;
            }
            KeyCode::Left | KeyCode::Right if pack.on_format && !pack.editing => {
                pack.step_format(code == KeyCode::Right);
            }
            _ => return false,
        }
        true
    }

    /// Enter on Pack, or on its Overwrite. A name that won't do keeps the
    /// dialog open under the error box, to be corrected.
    fn confirm_pack(&mut self) {
        let Dialog::Pack(pack) = &mut self.dialog else {
            return;
        };
        let target = match pack.target() {
            Ok(target) => target,
            Err(message) => {
                pack.editing = true;
                self.set_error(message);
                return;
            }
        };
        if !pack.overwrite {
            // Packing a file onto itself would only lose it. Of several
            // marked, an old archive of this format and name (an earlier
            // Pack's, all marked in place) is left out below and replaced,
            // after the question.
            let several = pack.items.len() > 1;
            let format = pack.format;
            if let Some((name, _)) = pack.items.iter().find(|(name, src)| {
                fs_ops::is_same_path(src, &target)
                    && !(several && crate::archive::format_of(name) == Some(format))
            }) {
                pack.editing = true;
                let message =
                    format!("{name} is what's being compressed: give the archive another name");
                self.set_error(message);
                return;
            }
            match std::fs::symlink_metadata(&target) {
                Ok(meta) if meta.is_dir() => {
                    pack.editing = true;
                    let message = format!(
                        "{} is a directory: give the archive another name",
                        target.display()
                    );
                    self.set_error(message);
                    return;
                }
                Ok(_) => {
                    // Replacing a file is destructive: like Copy's, this
                    // defaults to "no".
                    pack.overwrite = true;
                    pack.editing = false;
                    pack.on_format = false;
                    self.dialog_cancel_focused = true;
                    return;
                }
                Err(_) => {}
            }
        }
        let format = pack.format;
        let mut items = std::mem::take(&mut pack.items);
        // The archive never goes into itself: the old one it replaces
        // isn't packed (nor is the new one, `pack::pack` sees to that).
        if items.len() > 1 {
            items.retain(|(_, src)| !fs_ops::is_same_path(src, &target));
        }
        self.dialog = Dialog::None;
        if self.job.is_some() {
            self.set_error("Another operation is still running (Ctrl+B shows it)".to_string());
            return;
        }
        self.pack_format = format;
        state::save_pack_format(format.label());
        let side = self.active;
        let src_dir = self.active_pane_ref().real_dir().to_path_buf();
        self.active_pane().clear_marks();
        self.job = Some(Job::pack(items, src_dir, target, format, side));
        self.job_visible = true;
        self.job_cancel_focused = false;
    }

    /// F3: toggles the internal quick preview if that setting is on
    /// (keyboard focus stays on the file listing; Tab moves it onto the
    /// preview to scroll), closing it again on a second press regardless of
    /// which side currently has focus. Otherwise shells out to $PAGER/less
    /// as before.
    fn view_selected(&mut self) {
        // The console can't show a picture inside a pane, only full-screen.
        if !self.quick_view && self.show_image_on_console() {
            return;
        }
        // Open (with the pager set, only ever for what it can't show), F3
        // closes it, whatever is under the cursor now.
        if self.quick_view {
            self.quick_view = false;
            self.preview_focus = false;
            self.preview_find = None;
            return;
        }
        // A file in an archive isn't on disk for a pager to read: it's
        // always the built-in view there, as a diff is — and for a single
        // compressed file, which a pager would show as its raw bytes.
        let pane = self.active_pane_ref();
        if !self.internal_preview
            && !pane.in_archive()
            && !pane.in_changes()
            && preview::compressed_kind(pane).is_none()
        {
            self.request_external(ExternalRequest::View, "view");
            return;
        }
        if !self.has_preview_subject() {
            return;
        }
        self.quick_view = true;
        self.preview_scroll = 0;
        self.preview_hex = None;
        self.preview_hex_top = 0;
    }

    /// Whether the active pane has something under its cursor for the
    /// quick view to show: an entry, or a row of the Changes view.
    fn has_preview_subject(&self) -> bool {
        let pane = self.active_pane_ref();
        match &pane.changes {
            Some(changes) => {
                changes.selected_row().is_some() || changes.selected_commit_file().is_some()
            }
            None => pane.selected_entry().is_some(),
        }
    }

    /// Ctrl+G (Command > Git Changes): the active pane lists the repo's
    /// changes, or goes back to its directory. Outside a repo (or in an
    /// archive) a note says why not. With the git status setting off it
    /// asks git just for the view; whether it's a repo is told once git
    /// answers (`poll_git`).
    fn toggle_changes(&mut self) {
        self.end_quick_search();
        let git_status = self.git_status;
        let pane = self.active_pane();
        if pane.in_changes() {
            pane.close_changes();
            return;
        }
        let note = if pane.in_archive() {
            Some("Not a git repository: this is inside an archive")
        } else if git_status && pane.git.view.is_none() && !pane.git.is_pending() {
            Some("Not a git repository")
        } else {
            None
        };
        match note {
            Some(note) => self.set_notice(note.to_string()),
            None => pane.open_changes(),
        }
    }

    /// Enter in the Changes view: back to the listing, in the directory of
    /// the file under the cursor, on it. A deleted file's directory (or
    /// the nearest one still there) is shown, saying the file is gone.
    /// An unpushed commit is entered instead, like a directory, and its
    /// `..` goes back to the list; a file in it is gone to in the work
    /// tree, as a changed one is.
    fn go_to_change(&mut self) {
        let pane = self.active_pane();
        let root = pane.repo_root().map(Path::to_path_buf);
        if let (Some(changes), Some(root)) = (&mut pane.changes, &root) {
            if changes
                .commit
                .as_ref()
                .is_some_and(|view| view.selected == 0)
            {
                changes.leave_commit();
                return;
            }
            if changes.enter_commit(root) {
                return;
            }
        }
        let pane = self.active_pane_ref();
        let in_commit = pane.changes.as_ref().and_then(|c| c.selected_commit_file());
        let (shown, path) = match (pane.selected_change(), in_commit) {
            (Some(row), _) => (row.path.clone(), row.bare_path().to_string()),
            (None, Some((_, file))) => (file.path.clone(), file.path.clone()),
            (None, None) => return,
        };
        let Some(root) = root else {
            return;
        };
        let file = root.join(path);
        let exists = std::fs::symlink_metadata(&file).is_ok();
        let Some(mut dir) = file.parent().map(Path::to_path_buf) else {
            return;
        };
        while !dir.is_dir() && dir.starts_with(&root) && dir != root {
            let Some(up) = dir.parent() else { break };
            dir = up.to_path_buf();
        }
        let pane = self.active_pane();
        pane.leave_changes();
        let moved = if fs_ops::is_same_path(pane.real_dir(), &dir) {
            None
        } else {
            match pane.change_dir(&dir) {
                Ok(message) => message,
                Err(err) => Some(format!("Cannot open directory: {err:#}")),
            }
        };
        if let Some(message) = moved {
            self.set_error(message);
            return;
        }
        if exists {
            if let Some(name) = file.file_name() {
                let name = name.to_string_lossy().into_owned();
                self.active_pane().select_name(&name);
            }
        } else {
            self.set_notice(format!("{shown} is deleted: showing where it was"));
        }
    }

    /// The file F4 edits in the Changes view: a changed one's, or for a
    /// file in an unpushed commit, the one in the work tree now (it may
    /// be gone, or changed since).
    fn changes_file_to_edit(&self) -> Option<PathBuf> {
        let pane = self.active_pane_ref();
        match pane.selected_change_file() {
            Some((file, _)) => Some(file),
            None => pane.selected_commit_file().map(|(file, _)| file),
        }
    }

    /// F4 in the Changes view: the file under the cursor in the editor,
    /// while there's one on disk.
    fn edit_change(&mut self) {
        let Some(file) = self.changes_file_to_edit() else {
            return;
        };
        if !file.is_file() {
            let what = if file.is_dir() {
                "a directory"
            } else {
                "deleted"
            };
            self.set_notice(format!("Cannot edit {}: it is {what}", file.display()));
            return;
        }
        if !self.builtin_editor {
            self.external_request = Some(ExternalRequest::Edit(file));
            return;
        }
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.path == file || fs_ops::is_same_path(&editor.path, &file))
        {
            self.list_focus = false;
            return;
        }
        self.edit_path(file);
    }

    /// On a bare Linux console, queues the full-screen viewer for the selected
    /// entry if it's an image. Returns whether it did.
    fn show_image_on_console(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        {
            let pane = self.active_pane_ref();
            if self.selected_is_image()
                && crate::tty_image::on_console()
                && let Some(path) = pane.selected_path()
            {
                self.external_request = Some(ExternalRequest::ShowImage(path));
                return true;
            }
        }
        false
    }

    /// Pictures in archives aren't shown (only on disk), so not counted.
    fn selected_is_image(&self) -> bool {
        let pane = self.active_pane_ref();
        !pane.in_archive()
            && pane
                .selected_entry()
                .is_some_and(|entry| !entry.is_dir && preview::is_image(&entry.name))
    }

    /// Whether the quick-view pane is about to show its first picture, so
    /// the terminal has to be asked how to draw one. Never on a bare console,
    /// whose pictures are full-screen.
    pub fn image_preview_needs_detection(&self) -> bool {
        if !self.quick_view || self.image_preview.is_detected() || !self.selected_is_image() {
            return false;
        }
        #[cfg(target_os = "linux")]
        if crate::tty_image::on_console() {
            return false;
        }
        true
    }

    fn request_external(&mut self, make: fn(PathBuf) -> ExternalRequest, verb: &str) {
        let pane = self.active_pane();
        let Some(entry) = pane.selected_entry() else {
            return;
        };
        if entry.is_dir {
            self.set_status(format!("Cannot {verb} a directory"));
            return;
        }
        if let Some(path) = pane.selected_path() {
            self.external_request = Some(make(path));
        }
    }

    /// F4 with the built-in editor on: the selected file opens in the other
    /// pane, where F3 shows its preview (which it replaces). A file the
    /// editor can't save back exactly — binary, not UTF-8, huge — isn't
    /// opened at all.
    fn open_editor(&mut self) {
        let pane = self.active_pane_ref();
        let Some(entry) = pane.selected_entry() else {
            return;
        };
        if entry.is_dir {
            self.set_status("Cannot edit a directory".to_string());
            return;
        }
        let Some(path) = pane.selected_path() else {
            return;
        };
        match Editor::open(&path) {
            Ok(editor) => self.install_editor(editor),
            Err(message) => self.set_error(message),
        }
    }

    /// A key while the editor has the keyboard. With the find bar open,
    /// typing goes there, and of the editor's own keys only those that make
    /// sense alongside it still work.
    pub fn editor_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Result<()> {
        let Some(editor) = &mut self.editor else {
            return Ok(());
        };
        // In its pane, Tab hands the keyboard to the file list beside it, as
        // Tab does between the list and F3's preview; full screen, with no
        // list in sight, it's four spaces as ever.
        if code == KeyCode::Tab && !editor.full_screen {
            self.toggle_editor_focus();
            return Ok(());
        }
        let command = if editor.find.is_some() {
            if let Some(key) = editor::find_bar_key(code, modifiers) {
                editor.find_key(key);
                return Ok(());
            }
            match editor::command_for_key(code, modifiers) {
                Some(
                    command @ (EditorCommand::Save
                    | EditorCommand::ToggleFullScreen
                    | EditorCommand::Find
                    | EditorCommand::Paste
                    | EditorCommand::Help
                    | EditorCommand::Quit
                    | EditorCommand::Menu(_)),
                ) => command,
                _ => return Ok(()),
            }
        } else {
            match editor::command_for_key(code, modifiers) {
                Some(command) => command,
                None => return Ok(()),
            }
        };
        self.run_editor_command(command)
    }

    fn run_editor_command(&mut self, command: EditorCommand) -> Result<()> {
        let Some(editor) = &mut self.editor else {
            return Ok(());
        };
        match command {
            EditorCommand::Copy => {
                if let Some(text) = editor.selected_text() {
                    self.clipboard.copy(text);
                }
            }
            EditorCommand::Cut => {
                if let Some(text) = editor.cut() {
                    self.clipboard.copy(text);
                }
            }
            EditorCommand::Paste => {
                let text = self.clipboard.paste();
                self.editor_paste(&text);
            }
            EditorCommand::Save => {
                self.save_editor();
            }
            // Esc goes back a step at a time: a selection (a match F3 found,
            // or one made by hand) is let go of first, and only with nothing
            // selected does Esc close the editor.
            EditorCommand::Close if editor.selection().is_some() => editor.deselect(),
            EditorCommand::Close => self.close_editor(),
            // `pce` has no pane to go back to.
            EditorCommand::ToggleFullScreen if self.editor_only => {}
            EditorCommand::ToggleFullScreen => {
                editor.full_screen = !editor.full_screen;
                self.list_focus = false;
            }
            EditorCommand::Help => {
                self.help_open = true;
                self.help_page = EDITOR_HELP_PAGE;
            }
            EditorCommand::Rename => self.request_rename_edited_file(),
            EditorCommand::GotoLine => {
                self.request_goto_line();
            }
            EditorCommand::Quit => self.run_action(Action::Quit)?,
            EditorCommand::Menu(None) => self.open_menu(),
            EditorCommand::Menu(Some(letter)) => {
                if let Some(idx) = self.menu_category_for(letter) {
                    self.open_menu_at(idx);
                }
            }
            other => editor.apply(other),
        }
        Ok(())
    }

    fn apply_to_editor(&mut self, command: EditorCommand) {
        if let Some(editor) = &mut self.editor {
            editor.apply(command);
        }
    }

    /// Ctrl+V, or text the terminal pasted (bracketed paste).
    pub fn editor_paste(&mut self, text: &str) {
        if let Some(editor) = &mut self.editor {
            editor.insert_text(text);
        }
    }

    /// Edit > Wrap Lines, or Options > Wrap Lines: switches it for the open
    /// file and the quick view alike, and remembers it.
    fn toggle_wrap_lines(&mut self) {
        self.wrap_lines = !self.wrap_lines;
        // Hex rows don't wrap: nothing there to move.
        if self.quick_view && !self.preview_shows_hex() {
            self.preview_scroll =
                self.rescroll_preview_for_wrap(!self.wrap_lines, self.preview_scroll);
            self.preview_scroll_x = 0;
        }
        if let Some(editor) = &mut self.editor {
            editor.set_wrap(self.wrap_lines);
        }
        self.persist_settings();
    }

    /// Ctrl+S: writes the file back. A failure is reported and the editor
    /// stays open with the changes still marked unsaved. Returns whether it
    /// saved. Where it would write somewhere else than the user thinks —
    /// the file gone or replaced under the editor (see
    /// `check_edited_file`), or no file yet (Untitled) — it asks for a name
    /// (Save As) instead, and returns `false`.
    pub fn save_editor(&mut self) -> bool {
        let Some(editor) = &self.editor else {
            return false;
        };
        let path = editor.path.clone();
        if editor.untitled {
            self.open_save_as(None);
            return false;
        }
        // Not made yet (`pce new.txt`): made now — unless something else
        // took the name meanwhile, which isn't replaced unasked.
        if editor.new_file {
            if std::fs::symlink_metadata(&path).is_ok() {
                self.confirm_save_over(path);
                return false;
            }
            return self.write_editor_to(&path, false);
        }
        let still_it = match (editor.disk_id, fs_ops::file_identity(&path)) {
            (Some(was), Some(now)) => was.same_file(&now),
            (None, now) => now.is_some(),
            (Some(_), None) => false,
        };
        if !still_it {
            let suggestion = self.watch.moved_to.clone().unwrap_or(path);
            self.open_save_as(Some(&suggestion));
            return false;
        }
        self.write_editor_to(&path, false)
    }

    /// File > Save As (or a save that has to ask where): a name, in a field
    /// filled in with the file's own (or `suggestion`), next to the file
    /// unless a path says otherwise.
    fn open_save_as(&mut self, suggestion: Option<&Path>) {
        let Some(editor) = &self.editor else {
            return;
        };
        let path = suggestion.unwrap_or(&editor.path);
        let text = match (path.parent(), editor.path.parent(), path.file_name()) {
            _ if editor.untitled => "untitled.txt".to_string(),
            (Some(dir), Some(own_dir), Some(name)) if dir == own_dir => {
                name.to_string_lossy().into_owned()
            }
            _ => path.display().to_string(),
        };
        self.dialog = Dialog::TextInput {
            kind: TextInputKind::SaveAs,
            field: TextField::new(text),
            editing: true,
        };
        self.dialog_cancel_focused = false;
    }

    /// The name typed in Save As, as a path: `~` for home, and a relative
    /// one next to the edited file — for an untitled one, in the directory
    /// the user is in (the active pane's).
    fn save_as_target(&self, typed: &str) -> Option<PathBuf> {
        let editor = self.editor.as_ref()?;
        let typed = crate::transfer::expand_home(typed.trim())?;
        let base = if editor.untitled {
            // `pce` run in a directory that's gone: only a full path will do.
            Some(self.active_pane_ref().real_dir()).filter(|dir| dir.is_dir())
        } else {
            editor.path.parent()
        };
        if base.is_none() && !typed.is_absolute() {
            return None;
        }
        let target = if typed.is_absolute() {
            typed
        } else {
            base.map_or_else(|| typed.clone(), |dir| dir.join(&typed))
        };
        Some(without_dots(&target))
    }

    /// Saving onto `target`, which is there: asks first, No by default.
    fn confirm_save_over(&mut self, target: PathBuf) {
        self.dialog = Dialog::ConfirmSaveAs { target };
        self.dialog_cancel_focused = true;
    }

    /// Writes the editor's text to `path`, which from then on is the file
    /// it edits. With `show`, the panes put their cursor on it (Save As).
    fn write_editor_to(&mut self, path: &Path, show: bool) -> bool {
        let Some(editor) = &mut self.editor else {
            return false;
        };
        // A file that isn't there yet is made for this: only if it still
        // isn't (else Replace is asked), and with the permissions of the
        // file the text came from, so a private one's copy stays private.
        let new = std::fs::symlink_metadata(path).is_err();
        let mut damaged = false;
        let written = if new {
            let mode = if editor.untitled { None } else { editor.mode };
            fs_ops::write_new_file(path, &editor.to_bytes(), mode)
        } else if self.editor_only && editor.path == path {
            // `pce` as `$EDITOR`: whoever handed over the file may read it
            // back through the descriptor it holds (crontab -e insists).
            fs_ops::overwrite_in_place(path, &editor.to_bytes()).map_err(|failed| {
                damaged = failed.touched;
                failed.error
            })
        } else {
            fs_ops::write_file_safely(path, &editor.to_bytes())
        };
        if new
            && written
                .as_ref()
                .is_err_and(|err| err.kind() == std::io::ErrorKind::AlreadyExists)
        {
            self.confirm_save_over(path.to_path_buf());
            return false;
        }
        match written {
            Ok(()) => {
                editor.path = path.to_path_buf();
                editor.untitled = false;
                editor.new_file = false;
                let meta = std::fs::metadata(path).ok();
                editor.disk_id = meta.as_ref().map(fs_ops::identity_of);
                editor.mode = meta.as_ref().and_then(fs_ops::permission_bits);
                editor.mark_saved();
                editor.message = Some("Saved".to_string());
                self.watch = EditedFileWatch::default();
                self.damaged_file = None;
                self.set_status(format!("Saved {}", path.display()));
                // The new size and date, in whichever pane shows the file —
                // on the same entry, even if sorting by size or date moved it.
                let sides: &[Side] = if self.editor_only {
                    &[]
                } else {
                    &[Side::Left, Side::Right]
                };
                for &side in sides {
                    let pane = self.pane_mut(side);
                    let result = pane.reload_keeping_selection();
                    if show
                        && path.parent() == Some(pane.real_dir())
                        && let Some(name) = path.file_name()
                    {
                        pane.select_name(&name.to_string_lossy());
                    }
                    if let Err(err) = result {
                        self.set_error(format!("Cannot reload pane: {err}"));
                    }
                }
                true
            }
            Err(err) if damaged => {
                editor.message = Some("Not saved".to_string());
                self.damaged_file = Some(path.to_path_buf());
                self.set_error(format!(
                    "Cannot save {}: {err}. The file on disk may be damaged now: \
                     save again, or use Save As",
                    path.display()
                ));
                false
            }
            Err(err) => {
                editor.message = Some("Not saved".to_string());
                self.set_error(format!("Cannot save {}: {err}", path.display()));
                false
            }
        }
    }

    /// Esc in the editor: closes it, first asking about unsaved changes.
    fn close_editor(&mut self) {
        if self.editor.as_ref().is_some_and(Editor::is_modified) {
            self.dialog = Dialog::UnsavedChanges {
                quit_after: false,
                focused: 0,
            };
        } else {
            self.drop_editor();
        }
    }

    /// The editor goes, and the pane it took shows again what it showed
    /// before — the quick view of the selected entry, if that was open (its
    /// scroll resets by itself should the selection have moved meanwhile;
    /// see `sync_preview_scroll`).
    fn drop_editor(&mut self) {
        if self.editor_only {
            // Nothing behind it: closing the editor is the end.
            self.should_quit = true;
            return;
        }
        self.editor = None;
        self.list_focus = false;
        self.after_prompt = None;
        self.watch = EditedFileWatch::default();
        self.reset_menu();
        if let Some(view) = self.view_before_editor.take() {
            // A file entry, or a row of the Changes view (its diff).
            let subject_there = self.has_preview_subject();
            self.quick_view = view.quick_view && subject_there;
            self.preview_focus = view.preview_focus && self.quick_view;
            self.preview_scroll = if view.wrap_lines == self.wrap_lines {
                view.preview_scroll
            } else {
                self.rescroll_preview_for_wrap(view.wrap_lines, view.preview_scroll)
            };
            self.preview_scroll_x = if self.wrap_lines {
                0
            } else {
                view.preview_scroll_x
            };
        }
    }

    pub fn dialog_is_unsaved_changes(&self) -> bool {
        matches!(self.dialog, Dialog::UnsavedChanges { .. })
    }

    /// Left/Right (or Tab) across Save / Don't Save / Cancel.
    pub fn step_unsaved_focus(&mut self, forward: bool) {
        if let Dialog::UnsavedChanges { focused, .. } = &mut self.dialog {
            *focused = if forward {
                (*focused + 1) % 3
            } else {
                (*focused + 2) % 3
            };
        }
    }

    /// Enter in the unsaved-changes prompt. Save that fails keeps the editor
    /// open (the error says why), and doesn't quit either.
    pub fn activate_unsaved_button(&mut self) {
        let Dialog::UnsavedChanges {
            quit_after,
            focused,
        } = self.dialog
        else {
            return;
        };
        self.dialog = Dialog::None;
        let then = self.after_prompt.take().unwrap_or(if quit_after {
            AfterPrompt::Quit
        } else {
            AfterPrompt::Close
        });
        match focused {
            0 if !self.save_editor() => {
                // Save had to ask for a name (Untitled, or the file gone):
                // once saved under one, this goes on; Cancel there ends it.
                if matches!(
                    self.dialog,
                    Dialog::TextInput {
                        kind: TextInputKind::SaveAs,
                        ..
                    } | Dialog::ConfirmSaveAs { .. }
                ) {
                    self.after_prompt = Some(then);
                }
                return;
            }
            0 | 1 => {}
            _ => return,
        }
        self.carry_on(then);
    }

    /// What the unsaved-changes prompt was for, once its question is out of
    /// the way.
    fn carry_on(&mut self, then: AfterPrompt) {
        match then {
            AfterPrompt::Edit(editor) => self.install_editor(*editor),
            AfterPrompt::Untitled => self.install_editor(Editor::untitled()),
            AfterPrompt::QuickView => self.leave_for_quick_view(),
            AfterPrompt::Close => self.drop_editor(),
            AfterPrompt::Quit => {
                self.drop_editor();
                // The file was the question; a running copy is still worth
                // the usual warning.
                if self.job.is_some() {
                    self.dialog = Dialog::ConfirmQuit;
                    self.dialog_cancel_focused = false;
                } else {
                    self.quit();
                }
            }
        }
    }

    /// Save As (or its Replace) went ahead onto `target`: saved there, the
    /// unsaved-changes prompt it came from (if any) carries on; taken
    /// meanwhile, Replace is asked (and that carries on); failed, it all
    /// stops there, the editor as it was.
    fn finish_save_as(&mut self, target: &Path) {
        if self.write_editor_to(target, true) {
            if let Some(then) = self.after_prompt.take() {
                self.carry_on(then);
            }
        } else if !matches!(self.dialog, Dialog::ConfirmSaveAs { .. }) {
            self.after_prompt = None;
        }
    }

    /// How F8 deletes in `dir`: to the trash (copying into the home one
    /// where it must), or for good with the trash setting off or when
    /// `permanent` (Shift+F8).
    fn delete_kind_in(&self, dir: &Path, permanent: bool) -> DialogKind {
        if permanent || !self.use_trash {
            DialogKind::Delete
        } else if fs_ops::trash_needs_copy(dir) {
            DialogKind::TrashByCopy
        } else {
            DialogKind::Trash
        }
    }

    /// The Changes view's row under the cursor and the repo's top.
    fn selected_change_in_repo(&self) -> Option<(git_diff::ChangeRow, PathBuf)> {
        let pane = self.active_pane_ref();
        Some((
            pane.selected_change()?.clone(),
            pane.repo_root()?.to_path_buf(),
        ))
    }

    /// The F-key bar's (and the File menu's) word for F2, F3 and F8 in the
    /// Changes view: what they do to the row under the cursor. Shift+F8
    /// discards as F8 does; only a file it deletes goes for good.
    pub fn changes_fn_key_label(&self, action: Action) -> Option<&'static str> {
        if self.editor_has_focus() {
            return None;
        }
        // F3 shows a row's diff there, not the file.
        if action == Action::View && self.active_pane_ref().in_changes() {
            return Some("Diff");
        }
        let row = self.active_pane_ref().selected_change()?;
        let discard = git_diff::discard_action(row);
        match action {
            Action::Rename => Some(git_diff::stage_action(row).label()),
            Action::Delete => Some(discard.map_or("Discard", git_diff::RowAction::label)),
            Action::DeletePermanently => Some(match discard {
                Ok(action) if action.deletes_file() => "Delete Permanently",
                _ => "Discard",
            }),
            _ => None,
        }
    }

    /// F2 in the Changes view: the row's file staged, or unstaged if it is,
    /// at once — nothing is lost either way. A conflict whose file still
    /// has conflict markers asks first: staging marks it resolved.
    fn stage_change(&mut self) {
        let Some((row, root)) = self.selected_change_in_repo() else {
            return;
        };
        let file = root.join(row.bare_path());
        if row.letter == 'U' && git_diff::has_conflict_markers(&file) {
            self.dialog = Dialog::ConfirmChange(ChangeConfirm {
                action: git_diff::RowAction::Stage,
                row,
                root,
                delete_kind: DialogKind::Delete,
                on_disk: true,
            });
            self.dialog_cancel_focused = true;
            return;
        }
        self.run_stage(row, &root);
    }

    /// F2's git commands for `row`; the cursor follows its file to the row
    /// in the group it goes to, once git says where that is.
    fn run_stage(&mut self, row: git_diff::ChangeRow, root: &Path) {
        let action = git_diff::stage_action(&row);
        if self.run_change_commands(root, &row, action) {
            let verb = match action {
                git_diff::RowAction::Unstage => "Unstaged",
                _ => "Staged",
            };
            self.set_status(format!("{verb} {}", row.path));
            if let Some(changes) = &mut self.active_pane().changes {
                changes.follow = Some(crate::pane::Follow {
                    path: row.path.clone(),
                    group: action.lands_in(&row),
                    since: Instant::now(),
                });
            }
        }
        self.after_change();
    }

    /// F8 (Shift+F8: `permanent`) in the Changes view: asks first what
    /// would be lost, or says why the row can't be discarded.
    fn request_discard(&mut self, permanent: bool) {
        let Some((row, root)) = self.selected_change_in_repo() else {
            return;
        };
        let action = match git_diff::discard_action(&row) {
            Ok(action) => action,
            Err(note) => {
                self.set_notice(note);
                return;
            }
        };
        let file = root.join(row.bare_path());
        let delete_kind = self.delete_kind_in(file.parent().unwrap_or(&root), permanent);
        // Copying into the home trash runs as a job, which can't then go
        // on to take the file out of the index.
        if action == git_diff::RowAction::DropNew && delete_kind == DialogKind::TrashByCopy {
            self.set_notice(format!(
                "{}: no usable trash on this drive. Shift+F8 deletes it permanently",
                row.path
            ));
            return;
        }
        let on_disk = std::fs::symlink_metadata(&file).is_ok();
        self.dialog = Dialog::ConfirmChange(ChangeConfirm {
            action,
            row,
            root,
            delete_kind,
            on_disk,
        });
        self.dialog_cancel_focused = true;
    }

    /// Runs `action`'s git commands for `row` one after another; the first
    /// that fails stops it with git's message. Whether they all worked.
    fn run_change_commands(
        &mut self,
        root: &Path,
        row: &git_diff::ChangeRow,
        action: git_diff::RowAction,
    ) -> bool {
        for args in git_diff::action_commands(row, action) {
            if let Err(message) = git_diff::run_action(root, &args) {
                self.set_error(format!("{} {} failed: {message}", action.label(), row.path));
                return false;
            }
        }
        true
    }

    /// A confirmed F8 (or F2 on a conflict still marked) in the Changes
    /// view. A file to delete goes first, so that if it can't, git has
    /// changed nothing.
    fn run_change(&mut self, confirm: ChangeConfirm) {
        let ChangeConfirm {
            action,
            row,
            root,
            delete_kind,
            on_disk,
        } = confirm;
        if action == git_diff::RowAction::Stage {
            self.run_stage(row, &root);
            return;
        }
        let file = root.join(row.bare_path());
        if action == git_diff::RowAction::DeleteUntracked && delete_kind == DialogKind::TrashByCopy
        {
            // A job with its progress window, as F8 elsewhere.
            let _ = self.run_delete(delete_kind, vec![(row.path.clone(), file)]);
            return;
        }
        let trashing = delete_kind != DialogKind::Delete;
        if action.deletes_file() && on_disk {
            let deleted = if trashing {
                fs_ops::move_to_trash(&file)
            } else {
                fs_ops::delete_recursive(&file)
            };
            if let Err(err) = deleted {
                let hint = if trashing {
                    " (Shift+F8 deletes permanently instead)"
                } else {
                    ""
                };
                self.set_error(format!(
                    "{} {} failed: {err}{hint}",
                    delete_kind.verb(),
                    row.path
                ));
                self.after_change();
                return;
            }
        }
        if self.run_change_commands(&root, &row, action) {
            let message = if !action.deletes_file() {
                format!("Discarded the changes to {}", row.path)
            } else if on_disk && trashing {
                format!("Moved to trash {}", row.path)
            } else {
                format!("Deleted {}", row.path)
            };
            self.set_status(message);
        }
        self.after_change();
    }

    /// After git or a delete changed the repo: both panes listed again,
    /// which asks git for a fresh status too, and the edited file looked
    /// at (a discard may have put another one in its place).
    fn after_change(&mut self) {
        // Not `?`: the editor may be open beside the list, with changes.
        for side in [Side::Left, Side::Right] {
            if let Err(err) = self.pane_mut(side).reload() {
                self.set_error(format!("Cannot reload pane: {err}"));
            }
        }
        self.check_edited_file(true);
    }

    /// F8 (`Trash` or `Delete`, per the setting) and Shift+F8 (always
    /// `Delete`).
    fn request_delete(&mut self, kind: DialogKind) {
        let pane = self.active_pane();
        let items = pane.marked_items();
        let items = if items.is_empty() {
            let Some(path) = pane.selected_path() else {
                return;
            };
            let Some(entry) = pane.selected_entry() else {
                return;
            };
            vec![(entry.name.clone(), path)]
        } else {
            items
        };
        self.dialog = Dialog::Confirm { kind, items };
        self.dialog_cancel_focused = !kind.default_yes();
    }

    pub fn confirm_dialog(&mut self) -> Result<()> {
        match &self.dialog {
            Dialog::Confirm { kind, items } => {
                let kind = *kind;
                let items = items.clone();
                self.run_delete(kind, items)?;
            }
            Dialog::Transfer(_) => self.confirm_transfer(),
            Dialog::Pack(_) => self.confirm_pack(),
            Dialog::Rename { field, src, .. } => {
                // Whatever the outcome, this question is answered.
                let follow = std::mem::take(&mut self.renaming_edited_file);
                let mut renamed = None;
                let was_on = [&self.left, &self.right]
                    .map(|pane| pane.selected_path().as_deref() == Some(src.as_path()));
                let new_name = field.text().to_string();
                let src = src.clone();
                if new_name.trim().is_empty() {
                    self.set_status("Name cannot be empty".to_string());
                    self.dialog = Dialog::None;
                    return Ok(());
                }
                match src.parent() {
                    Some(parent) => {
                        let dest = parent.join(&new_name);
                        if fs_ops::rename_target_taken(&src, &dest) {
                            self.set_error(format!("Rename failed: \"{new_name}\" already exists"));
                        } else {
                            match fs_ops::move_path(&src, &dest) {
                                Ok(()) => {
                                    self.set_status(format!("Renamed to {new_name}"));
                                    renamed = Some((src.clone(), dest));
                                }
                                Err(err) => self.set_error(format!("Rename failed: {err}")),
                            }
                        }
                    }
                    None => self.set_error("Cannot rename: no parent directory".to_string()),
                }

                self.dialog = Dialog::None;
                // Not `?`: the editor may be open with unsaved changes.
                for side in [Side::Left, Side::Right] {
                    if let Err(err) = self.pane_mut(side).reload() {
                        self.set_error(format!("Cannot reload pane: {err}"));
                    }
                }
                if let Some((src, dest)) = renamed {
                    self.renaming_edited_file = follow;
                    self.after_rename(&src, &dest, was_on);
                }
            }
            Dialog::TextInput {
                kind: TextInputKind::Goto,
                field,
                ..
            } => {
                let typed = field.text().to_string();
                self.dialog = Dialog::None;
                self.goto_offset(&typed);
            }
            Dialog::TextInput {
                kind: TextInputKind::GotoLine,
                field,
                ..
            } => {
                let typed = field.text().to_string();
                self.dialog = Dialog::None;
                self.goto_line(&typed);
            }
            Dialog::TextInput { kind, field, .. }
                if matches!(
                    kind,
                    TextInputKind::SelectFiles | TextInputKind::UnselectFiles
                ) =>
            {
                let select = *kind == TextInputKind::SelectFiles;
                let patterns = field.text().to_string();
                let changed = self.active_pane().mark_matching(&patterns, select);
                let verb = if select { "Selected" } else { "Unselected" };
                self.set_status(format!("{verb} {changed} file(s) matching {patterns}"));
                self.dialog = Dialog::None;
            }
            Dialog::TextInput {
                kind: TextInputKind::SaveAs,
                field,
                ..
            } => {
                let typed = field.text().to_string();
                self.dialog = Dialog::None;
                if typed.trim().is_empty() {
                    self.set_status("Name cannot be empty".to_string());
                    return Ok(());
                }
                let Some(target) = self.save_as_target(&typed) else {
                    self.after_prompt = None;
                    self.set_error(format!(
                        "Cannot save as \"{}\": no current directory to put it in; \
                         give the full path",
                        typed.trim()
                    ));
                    return Ok(());
                };
                // Its own file, still the same one: just a save. (Without
                // a known identity — not on Unix or Windows — the name
                // alone decides.)
                let own = self.editor.as_ref().is_some_and(|editor| {
                    !editor.untitled
                        && editor.path == target
                        && match (editor.disk_id, fs_ops::file_identity(&target)) {
                            (Some(was), Some(now)) => was.same_file(&now),
                            (None, now) => now.is_some(),
                            (Some(_), None) => false,
                        }
                });
                // A dangling symlink counts as taken: saving would quietly
                // create the file it points to, somewhere else.
                let taken = std::fs::symlink_metadata(&target).is_ok();
                if taken && !own {
                    self.confirm_save_over(target);
                } else {
                    self.finish_save_as(&target);
                }
            }
            Dialog::TextInput { kind, field, .. } => {
                let kind = *kind;
                let name = field.text().to_string();
                if name.trim().is_empty() {
                    self.set_status("Name cannot be empty".to_string());
                    self.dialog = Dialog::None;
                    return Ok(());
                }
                let target = self.active_pane().real_dir().join(&name);

                match kind {
                    TextInputKind::MkDir => match std::fs::create_dir(&target) {
                        Ok(()) => self.set_status(format!("Created directory {name}")),
                        Err(err) => self.set_error(format!("MkDir failed: {err}")),
                    },
                    // create_new, not create: File::create truncates an
                    // existing file of that name to zero bytes.
                    TextInputKind::NewFile => match std::fs::File::create_new(&target) {
                        Ok(_) => self.set_status(format!("Created file {name}")),
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                            self.set_error(format!("New file failed: \"{name}\" already exists"))
                        }
                        Err(err) => self.set_error(format!("New file failed: {err}")),
                    },
                    TextInputKind::SelectFiles
                    | TextInputKind::UnselectFiles
                    | TextInputKind::SaveAs
                    | TextInputKind::Goto
                    | TextInputKind::GotoLine => {}
                }

                self.dialog = Dialog::None;
                self.left.reload()?;
                self.right.reload()?;
            }
            Dialog::ConfirmRenameSelected { dir, plan } => {
                let (done, errors) = bulk_rename::execute(dir, plan);
                if errors.is_empty() {
                    self.set_status(format!("Renamed {done} item(s) in {}", dir.display()));
                } else {
                    self.set_error(format!(
                        "Rename selected: {done} renamed, {} failed: {}",
                        errors.len(),
                        errors.join("; ")
                    ));
                }
                self.active_pane().clear_marks();
                self.dialog = Dialog::None;
                self.left.reload()?;
                self.right.reload()?;
            }
            Dialog::ConfirmQuit => {
                self.dialog = Dialog::None;
                self.quit();
            }
            Dialog::ConfirmSaveAs { target } => {
                let target = target.clone();
                self.dialog = Dialog::None;
                self.finish_save_as(&target);
            }
            Dialog::UnsavedChanges { .. } => self.activate_unsaved_button(),
            Dialog::ConfirmChange(confirm) => {
                let confirm = confirm.clone();
                self.dialog = Dialog::None;
                self.run_change(confirm);
            }
            Dialog::Settings { .. } | Dialog::None => {}
        }
        Ok(())
    }

    /// Enter on Copy/Move or Overwrite. Anything wrong with the target keeps
    /// the dialog open under the error box, so the path can be corrected
    /// without starting over.
    fn confirm_transfer(&mut self) {
        let base = self.active_pane_ref().real_dir().to_path_buf();
        let Dialog::Transfer(transfer) = &mut self.dialog else {
            return;
        };
        let kind = transfer.kind;
        let from = transfer.from.clone();
        let compressed = transfer.compressed;
        if let Some(overwrite) = transfer.overwrite.take() {
            self.start_transfer_job(kind, overwrite.items, overwrite.dest_dir, from, compressed);
            return;
        }
        let (items, dest_dir) = match transfer.resolve(&base) {
            Ok(resolved) => resolved,
            Err(message) => {
                self.set_error(message);
                return;
            }
        };
        if items
            .iter()
            .any(|(name, src)| fs_ops::is_same_path(src, &dest_dir.join(name)))
        {
            // Copying within one directory only needs a new name, so go
            // straight to the field for it.
            transfer.editing = true;
            self.set_error(
                "Source and destination are the same: change the name or path".to_string(),
            );
            return;
        }
        // Extract goes into a directory: a file (or a link) of its name in
        // the way is never extracted into, nor replaced. (An archive of one
        // file gives that file, asked about as Copy would.)
        if kind == DialogKind::Extract
            && compressed.is_none()
            && let [(name, src)] = items.as_slice()
            && from.as_ref().is_none_or(|archive| {
                archive
                    .inner_of(src)
                    .is_none_or(|inner| archive.is_dir(&inner))
            })
            && let Ok(meta) = std::fs::symlink_metadata(dest_dir.join(name))
            && !meta.is_dir()
        {
            transfer.editing = true;
            let what = if meta.file_type().is_symlink() {
                "a symlink"
            } else {
                "a file"
            };
            let message = format!(
                "\"{name}\" is {what}, not a directory: give another path to decompress to"
            );
            self.set_error(message);
            return;
        }
        // A single compressed file gives a file: a directory of its name
        // is in the way, never decompressed into. (A file there is asked
        // about as Copy would.)
        if compressed.is_some()
            && let [(name, _)] = items.as_slice()
            && dest_dir.join(name).is_dir()
        {
            transfer.editing = true;
            let message = format!("\"{name}\" is a directory: give another path to decompress to");
            self.set_error(message);
            return;
        }
        let conflicts = existing_destinations(&items, &dest_dir);
        if conflicts.is_empty() {
            self.start_transfer_job(kind, items, dest_dir, from, compressed);
            return;
        }
        transfer.overwrite = Some(Overwrite {
            items,
            dest_dir,
            conflicts,
        });
        // Replacing files is destructive, so like Delete this defaults to
        // "no", on the buttons where that can be seen.
        transfer.editing = false;
        self.dialog_cancel_focused = true;
    }

    /// What the Copy dialog confirmed: as `start_job`, or for a single
    /// compressed file its decompressing.
    fn start_transfer_job(
        &mut self,
        kind: DialogKind,
        items: Vec<(String, PathBuf)>,
        dest_dir: PathBuf,
        from: Option<std::sync::Arc<crate::archive::Archive>>,
        compressed: Option<crate::archive::Compressed>,
    ) {
        let Some(compressed) = compressed else {
            self.start_job(kind, items, dest_dir, from);
            return;
        };
        self.dialog = Dialog::None;
        if self.job.is_some() {
            self.set_error("Another operation is still running (Ctrl+B shows it)".to_string());
            return;
        }
        let Some((name, src)) = items.into_iter().next() else {
            return;
        };
        let src_dir = self.active_pane_ref().shown_path();
        self.active_pane().clear_marks();
        let reveal = Some((dest_dir.join(&name), self.active));
        let mut job = Job::decompress(name, src, compressed, src_dir, dest_dir);
        job.reveal = reveal;
        self.job = Some(job);
        self.job_visible = true;
        self.job_cancel_focused = false;
    }

    /// Copy/Move (and a Trash that has to copy) run on a worker thread with a
    /// progress window on top.
    fn start_job(
        &mut self,
        kind: DialogKind,
        items: Vec<(String, PathBuf)>,
        dest_dir: PathBuf,
        from: Option<std::sync::Arc<crate::archive::Archive>>,
    ) {
        self.dialog = Dialog::None;
        if self.job.is_some() {
            self.set_error("Another operation is still running (Ctrl+B shows it)".to_string());
            return;
        }
        let src_dir = self.active_pane_ref().shown_path();
        // A job already holds its own list, so the marks can go now.
        self.active_pane().clear_marks();
        // Extract's directory gets the cursor once it's there.
        let reveal = match items.as_slice() {
            [(name, _)] if kind == DialogKind::Extract => Some((dest_dir.join(name), self.active)),
            _ => None,
        };
        let mut job = Job::start(kind, items, src_dir, dest_dir, from);
        job.reveal = reveal;
        self.job = Some(job);
        self.job_visible = true;
        self.job_cancel_focused = false;
    }

    /// Runs a confirmed Delete/Trash: right here, or as a job for a Trash
    /// that has to copy.
    fn run_delete(&mut self, kind: DialogKind, items: Vec<(String, PathBuf)>) -> Result<()> {
        let src_dir = self.active_pane_ref().real_dir().to_path_buf();
        if kind == DialogKind::TrashByCopy {
            let dest_dir = fs_ops::home_trash_dir().unwrap_or_else(|| src_dir.clone());
            self.start_job(kind, items, dest_dir, None);
            return Ok(());
        }
        self.dialog = Dialog::None;
        self.active_pane().clear_marks();

        let trashing = match kind {
            DialogKind::Trash | DialogKind::TrashByCopy => true,
            DialogKind::Delete => false,
            // Never reach the delete loop below: their sources must survive.
            DialogKind::Copy | DialogKind::Move | DialogKind::Extract | DialogKind::Pack => {
                return Ok(());
            }
        };
        let mut done = 0usize;
        let mut errors: Vec<String> = Vec::new();
        for (name, src) in &items {
            let result = if trashing {
                fs_ops::move_to_trash(src)
            } else {
                fs_ops::delete_recursive(src)
            };
            match result {
                Ok(()) => done += 1,
                Err(err) => errors.push(format!("{name}: {err}")),
            }
        }

        if errors.is_empty() {
            let verb_done = if trashing {
                "Moved to trash"
            } else {
                "Deleted"
            };
            let message = match items.as_slice() {
                [(name, _)] => format!("{verb_done} {name}"),
                _ => format!("{verb_done} {done} items from {}", src_dir.display()),
            };
            self.set_status(message);
        } else {
            // Never fall back to a permanent delete on its own — point at
            // the explicit way to do that instead.
            let hint = if trashing {
                " (Shift+F8 deletes permanently instead)"
            } else {
                ""
            };
            self.set_error(format!(
                "{} failed for {} of {} item(s): {}{hint}",
                kind.verb(),
                errors.len(),
                items.len(),
                errors.join("; ")
            ));
        }

        // Not `?`: the editor may be open beside the list, with changes.
        for side in [Side::Left, Side::Right] {
            if let Err(err) = self.pane_mut(side).reload() {
                self.set_error(format!("Cannot reload pane: {err}"));
            }
        }
        self.check_edited_file(true);
        Ok(())
    }

    pub fn cancel_dialog(&mut self) {
        self.dialog = Dialog::None;
        self.after_prompt = None;
        self.renaming_edited_file = false;
    }

    /// The field of whichever dialog has one, and whether the focus is on it.
    fn dialog_field(&mut self) -> Option<(&mut TextField, &mut bool)> {
        match &mut self.dialog {
            Dialog::Transfer(transfer) => Some((&mut transfer.field, &mut transfer.editing)),
            Dialog::Pack(pack) => Some((&mut pack.field, &mut pack.editing)),
            Dialog::TextInput { field, editing, .. } | Dialog::Rename { field, editing, .. } => {
                Some((field, editing))
            }
            _ => None,
        }
    }

    pub fn dialog_has_field(&self) -> bool {
        matches!(
            self.dialog,
            Dialog::Transfer(_)
                | Dialog::Pack(_)
                | Dialog::TextInput { .. }
                | Dialog::Rename { .. }
        )
    }

    fn dialog_field_focused(&mut self) -> bool {
        self.dialog_field().is_some_and(|(_, editing)| *editing)
    }

    /// Enter acts on the highlighted button. From the field, where none is
    /// highlighted, it goes ahead with the dialog's action — except on an
    /// overwrite prompt whose target wasn't changed: replacing files takes an
    /// explicit Overwrite on the buttons.
    pub fn activate_dialog_button(&mut self) -> Result<()> {
        if self.dialog_field_focused() {
            if matches!(&self.dialog, Dialog::Transfer(t) if t.overwrite.is_some())
                || matches!(&self.dialog, Dialog::Pack(p) if p.overwrite)
            {
                return Ok(());
            }
            return self.confirm_dialog();
        }
        // The format row: Enter packs, whichever button was last chosen.
        if matches!(&self.dialog, Dialog::Pack(p) if p.on_format) {
            return self.confirm_dialog();
        }
        if self.dialog_cancel_focused {
            self.cancel_dialog();
            return Ok(());
        }
        self.confirm_dialog()
    }

    /// The field takes over Left/Right. Which button was chosen is kept, so
    /// Down comes back to it.
    pub fn focus_dialog_field(&mut self) {
        if let Some((_, editing)) = self.dialog_field() {
            *editing = true;
        }
    }

    pub fn focus_dialog_buttons(&mut self) {
        if let Some((_, editing)) = self.dialog_field() {
            *editing = false;
        }
        if let Dialog::Pack(pack) = &mut self.dialog {
            pack.on_format = false;
        }
    }

    pub fn dialog_field_left(&mut self) {
        if self.dialog_field_focused() {
            if let Some((field, _)) = self.dialog_field() {
                field.move_left();
            }
        } else {
            self.toggle_dialog_focus();
        }
    }

    pub fn dialog_field_right(&mut self) {
        if self.dialog_field_focused() {
            if let Some((field, _)) = self.dialog_field() {
                field.move_right();
            }
        } else {
            self.toggle_dialog_focus();
        }
    }

    pub fn dialog_field_home(&mut self) {
        if let Some((field, editing)) = self.dialog_field() {
            *editing = true;
            field.move_home();
        }
    }

    pub fn dialog_field_end(&mut self) {
        if let Some((field, editing)) = self.dialog_field() {
            *editing = true;
            field.move_end();
        }
    }

    pub fn dialog_field_insert(&mut self, c: char) {
        if let Some((field, _)) = self.dialog_field() {
            field.insert(c);
            self.after_field_edit();
        }
    }

    pub fn dialog_field_backspace(&mut self) {
        if let Some((field, _)) = self.dialog_field()
            && field.backspace()
        {
            self.after_field_edit();
        }
    }

    pub fn dialog_field_delete(&mut self) {
        if let Some((field, _)) = self.dialog_field()
            && field.delete()
        {
            self.after_field_edit();
        }
    }

    /// A changed Copy/Move target is a new question: whatever the overwrite
    /// prompt was asking about no longer applies, and Enter checks the new
    /// path. Cancel goes with the prompt that picked it; a button the user
    /// chose stays.
    fn after_field_edit(&mut self) {
        self.focus_dialog_field();
        if let Dialog::Transfer(transfer) = &mut self.dialog
            && transfer.overwrite.take().is_some()
        {
            self.dialog_cancel_focused = false;
        }
        if let Dialog::Pack(pack) = &mut self.dialog
            && std::mem::take(&mut pack.overwrite)
        {
            self.dialog_cancel_focused = false;
        }
    }

    pub fn request_mkdir(&mut self) {
        self.dialog = Dialog::TextInput {
            kind: TextInputKind::MkDir,
            field: TextField::new(String::new()),
            editing: true,
        };
        self.dialog_cancel_focused = false;
    }

    /// File > Select/Unselect Files: asks for wildcard patterns, starting
    /// from `*` (everything), as in Norton Commander.
    fn request_select_files(&mut self, kind: TextInputKind) {
        self.dialog = Dialog::TextInput {
            kind,
            field: TextField::new("*".to_string()),
            editing: true,
        };
        self.dialog_cancel_focused = false;
    }

    pub fn request_new_file(&mut self) {
        self.dialog = Dialog::TextInput {
            kind: TextInputKind::NewFile,
            field: TextField::new(String::new()),
            editing: true,
        };
        self.dialog_cancel_focused = false;
    }

    /// Left/Right in a dialog: swap which button — the primary action or
    /// Cancel — Enter would activate. There are only ever two, so this is a
    /// plain flip rather than tracking an index.
    pub fn toggle_dialog_focus(&mut self) {
        self.dialog_cancel_focused = !self.dialog_cancel_focused;
    }

    pub fn command_line_push(&mut self, c: char) {
        self.command_line.push(c);
    }

    pub fn command_line_backspace(&mut self) {
        self.command_line.pop();
    }

    /// Esc with the panes' keyboard, one thing at a time: a find match
    /// highlighted in the quick view goes first, then what's typed on the
    /// command line, then the quick view itself.
    pub fn escape(&mut self) {
        if self.clear_preview_match() {
            return;
        }
        if !self.command_line.is_empty() {
            self.command_line_clear();
            return;
        }
        // The file list's keyboard beside the editor: Esc closes it, as it
        // does from the editor itself.
        if self.editor.is_some() {
            self.close_editor();
            return;
        }
        if self.quick_view {
            self.quick_view = false;
            self.preview_focus = false;
            self.preview_find = None;
            return;
        }
        self.active_pane().close_changes();
    }

    pub fn command_line_clear(&mut self) {
        self.command_line.clear();
    }

    /// Submits the command line: if it holds a non-empty command, queues it
    /// as a shell request in the active pane's directory and clears the
    /// buffer, returning true. If it's empty, does nothing and returns
    /// false, so the caller can fall back to opening the selected entry
    /// instead (matching classic Norton Commander: Enter runs the typed
    /// command, or opens the selection when nothing was typed).
    pub fn submit_command_line(&mut self) -> bool {
        let command = self.command_line.trim().to_string();
        if command.is_empty() {
            return false;
        }
        self.command_line.clear();

        // `cd` is a shell builtin: run as `$SHELL -c "cd ..."` it would just
        // change a throwaway child process's directory and have no visible
        // effect at all. Handle it ourselves so it actually moves the pane.
        if let Some(target) = parse_cd_argument(&command) {
            match self.active_pane().change_dir(&target) {
                Ok(Some(message)) => self.set_error(message),
                Ok(None) => {}
                Err(err) => self.set_error(format!("cd failed: {err}")),
            }
            return true;
        }

        let cwd = self.active_pane().real_dir().to_path_buf();
        self.external_request = Some(ExternalRequest::Shell { command, cwd });
        true
    }
}

/// Extensions handed off to the desktop's default viewer on Enter, rather
/// than doing nothing. Deliberately just images/PDF/audio/video/HTML —
/// anything else (including plain text) stays as-is rather than risking
/// guessing wrong about what the user wants to happen.
/// A file as `App::reads_as_text` knows it — path, modification time and
/// size — and whether the editor takes it.
type TextCheck = ((PathBuf, Option<std::time::SystemTime>, u64), bool);

const MEDIA_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "tiff", "tif", "ico", "pdf", "mp4", "mov",
    "mkv", "avi", "webm", "mp3", "wav", "flac", "ogg", "m4a", "html", "htm",
];

/// The format Pack offers first: the one used last, if Pack still makes
/// it (a `tar` saved before it stopped doesn't), else zip. A stale label
/// stays in its file until the next Pack saves over it.
fn remembered_pack_format(saved: Option<String>) -> Format {
    saved
        .and_then(|label| Format::from_label(&label))
        .unwrap_or(Format::Zip)
}

fn is_media_file(name: &str) -> bool {
    has_extension(name, MEDIA_EXTENSIONS)
}

/// Whether `name`'s extension, in any case, is one of `extensions`.
pub(crate) fn has_extension(name: &str, extensions: &[&str]) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| extensions.contains(&ext.to_lowercase().as_str()))
}

/// Recognizes `cd`, `cd <path>`, `cd ~`, and `cd ~/path` on the command
/// line, returning the target directory (with `~` expanded, but otherwise
/// unresolved — resolution against the current directory happens in
/// `Pane::change_dir`). Returns `None` for anything else, including a word
/// that merely starts with "cd" (e.g. "cdiff").
fn parse_cd_argument(command: &str) -> Option<PathBuf> {
    let rest = command.strip_prefix("cd")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let arg = rest.trim();
    if arg.is_empty() {
        return dirs::home_dir();
    }
    transfer::expand_home(arg)
}

/// Names of the items whose Copy/Move target in `dest_dir` already exists.
/// An item that *is* its own target (both panes in the same directory) is
/// left out: that isn't an overwrite, and `fs_ops` refuses it with its own
/// message.
fn existing_destinations(items: &[(String, PathBuf)], dest_dir: &Path) -> Vec<String> {
    items
        .iter()
        .filter(|(name, src)| {
            let dest = dest_dir.join(name);
            std::fs::symlink_metadata(&dest).is_ok() && !fs_ops::is_same_path(src, &dest)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_remembered_format_pack_no_longer_makes_falls_back_to_zip() {
        let saved = |label: &str| remembered_pack_format(Some(label.to_string()));
        assert_eq!(saved("tar.gz"), Format::TarGz);
        assert_eq!(saved("zip"), Format::Zip);
        // Made by Pack once, opened only now.
        assert_eq!(saved("tar"), Format::Zip);
        assert_eq!(saved("tar.xz"), Format::Zip);
        assert_eq!(saved(""), Format::Zip);
        assert_eq!(remembered_pack_format(None), Format::Zip);
    }

    #[test]
    fn every_setting_switch_has_one_side_per_value() {
        for item in SettingItem::ALL {
            let [(_, left), (_, right)] = item.sides();
            assert_ne!(
                left, right,
                "{item:?} needs one side for true and one for false"
            );
        }
    }

    #[test]
    fn lists_only_items_whose_destination_exists() {
        let dir = std::env::temp_dir().join("pc_test_existing_destinations");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        for name in ["new.txt", "both.txt"] {
            std::fs::write(dir.join("src").join(name), "src").unwrap();
        }
        std::fs::write(dir.join("dest/both.txt"), "dest").unwrap();
        let items: Vec<(String, PathBuf)> = ["new.txt", "both.txt"]
            .iter()
            .map(|name| (name.to_string(), dir.join("src").join(name)))
            .collect();

        assert_eq!(
            existing_destinations(&items, &dir.join("dest")),
            vec!["both.txt"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copying_onto_itself_is_not_an_overwrite_conflict() {
        let dir = std::env::temp_dir().join("pc_test_existing_destinations_same");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let items = vec![("a.txt".to_string(), dir.join("a.txt"))];

        assert!(existing_destinations(&items, &dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An app with the left pane active on `left` and the other on `right`.
    fn app_with_panes(left: &Path, right: &Path) -> App {
        let mut app = App::new().unwrap();
        app.left = Pane::new(left.to_path_buf(), false).unwrap();
        app.right = Pane::new(right.to_path_buf(), false).unwrap();
        app.active = Side::Left;
        app
    }

    fn select(app: &mut App, name: &str) {
        let index = app
            .left
            .entries
            .iter()
            .position(|entry| entry.name == name)
            .unwrap();
        app.left.selected = index;
    }

    /// Polls until nothing is being read in the background any more.
    fn settle(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.archive_load.is_some() || !app.reindexing.is_empty() {
            assert!(Instant::now() < deadline, "the archive never came");
            app.poll_archive().unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Enter on `name` in the left pane, the archive's index come.
    fn enter(app: &mut App, name: &str) {
        select(app, name);
        app.run_action(Action::Open).unwrap();
        settle(app);
    }

    /// The quick view of the left pane, once it's done reading.
    fn settled_preview(app: &App) -> preview::PreviewContent {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match preview::build_preview(&app.left) {
                preview::PreviewContent::Loading => {
                    assert!(Instant::now() < deadline, "the preview never came");
                    std::thread::sleep(Duration::from_millis(2));
                }
                content => return content,
            }
        }
    }

    /// An indexer that holds each indexing back until `gate` is sent to,
    /// then indexes as usual — so a test sees "Reading archive…" however
    /// fast the machine.
    fn gated_indexer() -> (Indexer, std::sync::mpsc::Sender<()>) {
        let (gate, wait) = std::sync::mpsc::channel::<()>();
        let wait = std::sync::Mutex::new(wait);
        let indexer: Indexer = Arc::new(move |path: &Path, cancel: &AtomicBool| {
            let _ = wait.lock().unwrap().recv();
            crate::archive::index(path, Some(cancel))
        });
        (indexer, gate)
    }

    fn wait_for_job(app: &mut App) {
        while app.job.is_some() {
            app.poll_job().unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.dialog_field_insert(c);
        }
    }

    fn overwrite_conflicts(app: &App) -> Option<Vec<String>> {
        match &app.dialog {
            Dialog::Transfer(transfer) => transfer.overwrite.as_ref().map(|o| o.conflicts.clone()),
            _ => None,
        }
    }

    #[test]
    fn copy_within_one_directory_works_once_the_name_is_changed() {
        let dir = std::env::temp_dir().join("pc_test_transfer_same_dir");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let mut app = app_with_panes(&dir, &dir);
        select(&mut app, "a.txt");

        app.request_copy();
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.take().is_some());
        assert!(app.dialog_has_field() && app.job.is_none());

        // "a.txt" -> "a2.txt": into the name, before the extension.
        for _ in 0..4 {
            app.dialog_field_left();
        }
        type_text(&mut app, "2");
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);

        assert_eq!(std::fs::read(dir.join("a2.txt")).unwrap(), b"x");
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"x");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn overwrite_prompt_can_be_escaped_by_editing_the_name() {
        let dir = std::env::temp_dir().join("pc_test_transfer_conflict");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        std::fs::write(dir.join("src/a"), "new").unwrap();
        std::fs::write(dir.join("dest/a"), "old").unwrap();
        let mut app = app_with_panes(&dir.join("src"), &dir.join("dest"));
        select(&mut app, "a");

        app.request_copy();
        app.confirm_dialog().unwrap();
        assert_eq!(overwrite_conflicts(&app), Some(vec!["a".to_string()]));
        assert!(app.dialog_cancel_focused);

        type_text(&mut app, "b");
        assert_eq!(overwrite_conflicts(&app), None);
        assert!(!app.dialog_cancel_focused);
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);

        assert_eq!(std::fs::read(dir.join("dest/ab")).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("dest/a")).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn edited_name_that_collides_asks_and_overwrite_replaces_it() {
        let dir = std::env::temp_dir().join("pc_test_transfer_new_conflict");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        std::fs::write(dir.join("src/a"), "new").unwrap();
        std::fs::write(dir.join("dest/ab"), "old").unwrap();
        let mut app = app_with_panes(&dir.join("src"), &dir.join("dest"));
        select(&mut app, "a");

        app.request_copy();
        type_text(&mut app, "b");
        app.confirm_dialog().unwrap();
        assert_eq!(overwrite_conflicts(&app), Some(vec!["ab".to_string()]));
        assert_eq!(std::fs::read(dir.join("dest/ab")).unwrap(), b"old");

        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert_eq!(std::fs::read(dir.join("dest/ab")).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn enter_in_the_field_copies_but_never_overwrites_unasked() {
        let dir = std::env::temp_dir().join("pc_test_transfer_enter");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        std::fs::write(dir.join("src/a"), "new").unwrap();
        std::fs::write(dir.join("dest/a"), "old").unwrap();
        std::fs::write(dir.join("dest/ab"), "old").unwrap();
        let mut app = app_with_panes(&dir.join("src"), &dir.join("dest"));
        select(&mut app, "a");

        // Enter from the field on a target that's taken: asks, on the buttons.
        app.request_copy();
        app.focus_dialog_field();
        app.activate_dialog_button().unwrap();
        assert_eq!(overwrite_conflicts(&app), Some(vec!["a".to_string()]));
        assert!(app.dialog_cancel_focused);

        // Back in the field with the target unchanged: Enter does nothing.
        app.focus_dialog_field();
        app.activate_dialog_button().unwrap();
        assert!(overwrite_conflicts(&app).is_some());
        assert_eq!(std::fs::read(dir.join("dest/a")).unwrap(), b"old");

        // Another taken name: asks again rather than replacing it.
        type_text(&mut app, "b");
        app.activate_dialog_button().unwrap();
        assert_eq!(overwrite_conflicts(&app), Some(vec!["ab".to_string()]));
        assert_eq!(std::fs::read(dir.join("dest/ab")).unwrap(), b"old");

        // A free name: Enter copies straight from the field.
        type_text(&mut app, "c");
        app.activate_dialog_button().unwrap();
        wait_for_job(&mut app);
        assert_eq!(std::fs::read(dir.join("dest/abc")).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn down_returns_to_the_button_that_was_chosen() {
        let dir = std::env::temp_dir().join("pc_test_transfer_focus");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), "x").unwrap();
        let mut app = app_with_panes(&dir, &dir);
        select(&mut app, "a");

        // Copy starts on Copy; choose Cancel, go up and back down.
        app.request_copy();
        assert!(!app.dialog_cancel_focused);
        app.dialog_field_right();
        assert!(app.dialog_cancel_focused);
        app.focus_dialog_field();
        app.dialog_field_left();
        app.focus_dialog_buttons();
        assert!(
            app.dialog_cancel_focused,
            "Left in the field moved the cursor"
        );

        // Typing in between doesn't change the choice either.
        app.focus_dialog_field();
        app.dialog_field_insert('b');
        app.focus_dialog_buttons();
        assert!(app.dialog_cancel_focused);

        // And the buttons switch again once back on them.
        app.dialog_field_left();
        assert!(!app.dialog_cancel_focused);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rename_starts_in_the_field_and_edits_anywhere_in_the_name() {
        let dir = std::env::temp_dir().join("pc_test_rename_cursor");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let mut app = app_with_panes(&dir, &dir);
        select(&mut app, "a.txt");

        app.request_rename();
        for _ in 0..4 {
            app.dialog_field_left();
        }
        assert!(!app.dialog_cancel_focused, "Left moved the cursor");
        type_text(&mut app, "2");
        app.activate_dialog_button().unwrap();

        assert!(dir.join("a2.txt").exists() && !dir.join("a.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rename_buttons_are_reached_with_down() {
        let dir = std::env::temp_dir().join("pc_test_rename_buttons");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), "x").unwrap();
        let mut app = app_with_panes(&dir, &dir);
        select(&mut app, "a");

        app.request_rename();
        type_text(&mut app, "b");
        app.focus_dialog_buttons();
        app.dialog_field_right();
        assert!(app.dialog_cancel_focused);
        app.activate_dialog_button().unwrap();

        assert!(!app.dialog_has_field());
        assert!(dir.join("a").exists() && !dir.join("ab").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn new_directory_edits_mid_name_too() {
        let dir = std::env::temp_dir().join("pc_test_mkdir_cursor");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app_with_panes(&dir, &dir);

        app.request_mkdir();
        type_text(&mut app, "ac");
        app.dialog_field_left();
        type_text(&mut app, "b");
        app.activate_dialog_button().unwrap();

        assert!(dir.join("abc").is_dir());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An app on a fresh temp directory holding `files`, the first one
    /// selected, with the built-in editor on.
    fn app_with_files(name: &str, files: &[(&str, &[u8])]) -> (App, PathBuf) {
        let dir = fs_ops::test_dir(&format!("pc_test_{name}"));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for (file, contents) in files {
            std::fs::write(dir.join(file), contents).unwrap();
        }
        let mut app = app_with_panes(&dir, &dir);
        app.builtin_editor = true;
        app.wrap_lines = false;
        if let Some((first, _)) = files.first() {
            select(&mut app, first);
        }
        (app, dir)
    }

    fn keys(app: &mut App, text: &str) {
        for c in text.chars() {
            app.editor_key(KeyCode::Char(c), KeyModifiers::NONE)
                .unwrap();
        }
    }

    #[test]
    fn copy_and_move_wait_while_the_quick_view_covers_the_other_pane() {
        let (mut app, dir) = app_with_files("quick_view_copy", &[("a.txt", b"hello\n")]);
        assert!(app.action_enabled(Action::Copy));
        app.run_action(Action::View).unwrap();
        assert!(app.quick_view);
        for action in [Action::Copy, Action::Move] {
            assert!(!app.action_enabled(action), "{action:?} greyed out");
            app.run_action(action).unwrap();
            assert!(
                matches!(app.dialog, Dialog::None),
                "{action:?} asks nothing"
            );
            let note = app.error_dialog.take().unwrap();
            assert!(note.contains("quick view"), "{note}");
        }
        // Other things on the list still work beside the quick view.
        assert!(app.action_enabled(Action::MkDir));
        // With the quick view closed, Copy is back.
        app.run_action(Action::View).unwrap();
        assert!(!app.quick_view);
        assert!(app.action_enabled(Action::Copy));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn f4_edits_in_the_other_pane_and_esc_asks_before_dropping_changes() {
        let (mut app, dir) = app_with_files("editor_close", &[("a.txt", b"hello\n")]);
        app.quick_view = true;
        app.run_action(Action::Edit).unwrap();
        assert!(app.editor.is_some());
        assert!(!app.quick_view, "the editor replaces the quick view");

        app.editor_key(KeyCode::F(4), KeyModifiers::NONE).unwrap();
        assert!(app.editor.as_ref().unwrap().full_screen);
        app.editor_key(KeyCode::F(4), KeyModifiers::NONE).unwrap();
        assert!(!app.editor.as_ref().unwrap().full_screen);

        keys(&mut app, "ą");
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(matches!(
            app.dialog,
            Dialog::UnsavedChanges {
                quit_after: false,
                focused: 0
            }
        ));
        // Cancel keeps editing; Don't Save closes without touching the file.
        app.step_unsaved_focus(false);
        app.activate_unsaved_button();
        assert!(app.editor.is_some());
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        app.step_unsaved_focus(true);
        app.activate_unsaved_button();
        assert!(app.editor.is_none());
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"hello\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ctrl_s_saves_and_the_pane_shows_the_new_size() {
        let (mut app, dir) = app_with_files("editor_save", &[("a.txt", b"one\r\ntwo\r\n")]);
        app.run_action(Action::Edit).unwrap();
        app.editor_key(KeyCode::End, KeyModifiers::NONE).unwrap();
        keys(&mut app, " więcej");
        app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
            .unwrap();
        let saved = "one więcej\r\ntwo\r\n";
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), saved);
        let editor = app.editor.as_ref().unwrap();
        assert!(!editor.is_modified());
        let entry = &app.left.entries[app.left.selected];
        assert_eq!(entry.size, saved.len() as u64);
        // Nothing left to ask about.
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.editor.is_none());
        assert!(matches!(app.dialog, Dialog::None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quitting_with_unsaved_changes_offers_to_save_first() {
        let (mut app, dir) = app_with_files("editor_quit", &[("a.txt", b"x")]);
        app.run_action(Action::Edit).unwrap();
        keys(&mut app, "y");
        app.editor_key(KeyCode::Char('q'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(matches!(
            app.dialog,
            Dialog::UnsavedChanges {
                quit_after: true,
                ..
            }
        ));
        app.activate_unsaved_button();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"yx");
        assert!(app.should_quit);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_save_keeps_the_editor_open_and_modified() {
        let (mut app, dir) = app_with_files("editor_save_fails", &[("a.txt", b"x")]);
        app.run_action(Action::Edit).unwrap();
        keys(&mut app, "y");
        // The file's place is taken by a directory: neither writing in place
        // nor renaming over it can work. The file is moved aside, not
        // removed, so the directory can't get its freed inode and pass for it.
        std::fs::rename(dir.join("a.txt"), dir.join("a.old")).unwrap();
        std::fs::create_dir(dir.join("a.txt")).unwrap();
        app.run_action(Action::Quit).unwrap();
        app.activate_unsaved_button();
        assert!(!app.should_quit);
        // Not the same file there any more: Save asks where to save.
        assert!(matches!(
            app.dialog,
            Dialog::TextInput {
                kind: TextInputKind::SaveAs,
                ..
            }
        ));
        assert!(app.editor.as_ref().unwrap().is_modified());
        // Saving onto that name anyway: there's a directory in the way.
        app.confirm_dialog().unwrap();
        assert!(matches!(app.dialog, Dialog::ConfirmSaveAs { .. }));
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_some());
        assert!(app.editor.as_ref().unwrap().is_modified());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn files_the_editor_cannot_round_trip_are_not_opened() {
        let (mut app, dir) = app_with_files(
            "editor_refuse",
            &[("bin.dat", b"\x7fELF\0\0"), ("latin2.txt", b"\xb1\xea")],
        );
        app.run_action(Action::Edit).unwrap();
        assert!(app.editor.is_none());
        assert!(app.error_dialog.take().unwrap().contains("External editor"));
        select(&mut app, "latin2.txt");
        app.run_action(Action::Edit).unwrap();
        assert!(app.editor.is_none());
        assert!(app.error_dialog.take().unwrap().contains("UTF-8"));
        select(&mut app, "sub");
        app.run_action(Action::Edit).unwrap();
        assert!(app.editor.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn external_editor_setting_keeps_f4_on_editor_env() {
        let (mut app, dir) = app_with_files("editor_external", &[("a.txt", b"x")]);
        app.builtin_editor = false;
        app.run_action(Action::Edit).unwrap();
        assert!(app.editor.is_none());
        assert!(matches!(
            app.external_request,
            Some(ExternalRequest::Edit(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn menu_opens_over_the_editor_but_altgr_letters_are_typed() {
        let (mut app, dir) = app_with_files("editor_menu", &[("a.txt", b"")]);
        app.run_action(Action::Edit).unwrap();
        assert_eq!(app.menu_bar()[1].title, "Edit");
        app.editor_key(KeyCode::Char('e'), KeyModifiers::ALT)
            .unwrap();
        assert!(app.menu_open);
        assert_eq!(app.menu_category, 1);
        app.close_menu();
        for modifiers in [
            KeyModifiers::NONE,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ] {
            app.editor_key(KeyCode::Char('ł'), modifiers).unwrap();
        }
        assert!(!app.menu_open);
        assert_eq!(app.editor.as_ref().unwrap().lines(), ["łłł"]);
        app.editor_key(KeyCode::F(9), KeyModifiers::NONE).unwrap();
        assert!(app.menu_open);
        // Pane actions are grayed out behind the editor; its own aren't.
        assert!(!app.action_enabled(Action::Copy));
        assert!(app.action_enabled(Action::Save));
        app.close_menu();
        app.editor = None;
        assert_eq!(app.menu_bar()[1].title, "Options");
        assert!(!app.action_enabled(Action::Save));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Gives this test thread a settings directory of its own (empty), in
    /// place of none at all; see `state::test_dir`.
    fn own_settings_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pc_test_cfg_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        state::test_dir::set(Some(dir.clone()));
        dir
    }

    #[test]
    fn wrap_lines_menu_item_switches_wrapping_and_is_remembered() {
        let config = own_settings_dir("wrap");
        let (mut app, dir) = app_with_files("editor_wrap", &[("a.txt", b"")]);
        app.run_action(Action::Edit).unwrap();
        assert_eq!(app.menu_shortcut(Action::WrapLines), Some("[ ]"));
        app.run_action(Action::WrapLines).unwrap();
        assert_eq!(app.menu_shortcut(Action::WrapLines), Some("[x]"));
        let saved = std::fs::read_to_string(config.join("settings")).unwrap();
        assert!(saved.contains("wrap_lines=true"), "{saved}");
        // The next start, and the next file opened, wrap too.
        let mut again = App::new().unwrap();
        assert!(again.wrap_lines);
        again.left = Pane::new(dir.clone(), false).unwrap();
        select(&mut again, "a.txt");
        again.run_action(Action::Edit).unwrap();
        assert_eq!(again.menu_shortcut(Action::WrapLines), Some("[x]"));
        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn editor_settings_default_and_persist() {
        let config = own_settings_dir("editor_settings");
        let mut app = App::new().unwrap();
        assert!(app.builtin_editor, "the built-in editor is the default");
        assert!(!app.editor_focus_mode, "the regular view is the default");
        assert!(!app.wrap_lines, "no wrapping by default, as in Notepad");
        app.set_setting_value(SettingItem::BuiltinEditor, false);
        app.set_setting_value(SettingItem::EditorFocusMode, true);
        app.persist_settings();
        let saved = std::fs::read_to_string(config.join("settings")).unwrap();
        for line in [
            "builtin_editor=false",
            "editor_focus_mode=true",
            "wrap_lines=false",
        ] {
            assert!(saved.lines().any(|l| l == line), "{line} in {saved}");
        }
        let app = App::new().unwrap();
        assert!(!app.builtin_editor);
        assert!(app.editor_focus_mode);
        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn with_the_find_bar_open_only_its_keys_and_a_few_commands_work() {
        let (mut app, dir) = app_with_files("editor_find_keys", &[("a.txt", b"kot pies\n")]);
        app.run_action(Action::Edit).unwrap();
        keys(&mut app, "x");
        app.editor_key(KeyCode::Char('f'), KeyModifiers::CONTROL)
            .unwrap();
        keys(&mut app, "pies");
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.find.as_ref().unwrap().field.text(), "pies");
        assert_eq!(editor.lines(), ["xkot pies"], "letters go to the bar");
        let selection = editor.selection();
        // Undo and Select All belong to the text, not to the bar.
        for letter in ['z', 'a', 'y', 'x', 'v'] {
            app.editor_key(KeyCode::Char(letter), KeyModifiers::CONTROL)
                .unwrap();
        }
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.lines(), ["xkot pies"]);
        assert_eq!(editor.selection(), selection);
        assert!(editor.find.is_some());
        // Saving does work.
        app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
            .unwrap();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"xkot pies\n");
        assert!(!app.editor.as_ref().unwrap().is_modified());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copy_cut_and_paste_go_through_the_apps_clipboard() {
        let (mut app, dir) = app_with_files("editor_clipboard", &[("a.txt", b"ala ma")]);
        app.run_action(Action::Edit).unwrap();
        let ctrl = |app: &mut App, letter| {
            app.editor_key(KeyCode::Char(letter), KeyModifiers::CONTROL)
                .unwrap();
        };
        ctrl(&mut app, 'a');
        ctrl(&mut app, 'c');
        app.editor_key(KeyCode::End, KeyModifiers::NONE).unwrap();
        keys(&mut app, " ");
        ctrl(&mut app, 'v');
        assert_eq!(app.editor.as_ref().unwrap().lines(), ["ala ma ala ma"]);
        // Cut with nothing selected keeps the clipboard as it was.
        ctrl(&mut app, 'x');
        assert_eq!(app.clipboard.paste(), "ala ma");
        app.editor_key(KeyCode::Home, KeyModifiers::SHIFT).unwrap();
        ctrl(&mut app, 'x');
        assert_eq!(app.editor.as_ref().unwrap().lines(), [""]);
        assert_eq!(app.clipboard.paste(), "ala ma ala ma");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn closing_the_editor_brings_back_the_quick_view_it_replaced() {
        let (mut app, dir) = app_with_files("editor_back_to_view", &[("a.txt", b"x\n")]);
        app.run_action(Action::View).unwrap();
        app.preview_focus = true;
        app.preview_scroll = 3;
        app.run_action(Action::Edit).unwrap();
        assert!(!app.quick_view && !app.preview_focus);
        // Closed full screen, Esc goes back to the view all the same.
        app.editor_key(KeyCode::F(4), KeyModifiers::NONE).unwrap();
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.editor.is_none());
        assert!(app.quick_view && app.preview_focus);
        assert_eq!(app.preview_scroll, 3);

        // Through the unsaved-changes prompt, with either answer.
        for (button, saved) in [(1, "x\n"), (0, "yx\n")] {
            app.run_action(Action::Edit).unwrap();
            keys(&mut app, "y");
            app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
            for _ in 0..button {
                app.step_unsaved_focus(true);
            }
            app.activate_unsaved_button();
            assert!(app.editor.is_none());
            assert!(app.quick_view && app.preview_focus, "button {button}");
            assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), saved);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn closing_the_editor_opened_from_the_listing_goes_back_to_it() {
        let (mut app, dir) = app_with_files("editor_back_to_list", &[("a.txt", b"x")]);
        app.run_action(Action::Edit).unwrap();
        app.editor_key(KeyCode::F(4), KeyModifiers::NONE).unwrap();
        keys(&mut app, "y");
        app.run_action(Action::Close).unwrap();
        assert!(matches!(app.dialog, Dialog::UnsavedChanges { .. }));
        app.activate_unsaved_button();
        assert!(app.editor.is_none());
        assert!(!app.quick_view && !app.preview_focus);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// F2 in the editor, the field cleared and `name` typed in its place.
    fn rename_edited_file_to(app: &mut App, name: &str) {
        app.editor_key(KeyCode::F(2), KeyModifiers::NONE).unwrap();
        assert!(matches!(app.dialog, Dialog::Rename { .. }));
        while matches!(&app.dialog, Dialog::Rename { field, .. } if !field.text().is_empty()) {
            app.dialog_field_backspace();
        }
        type_text(app, name);
        app.confirm_dialog().unwrap();
    }

    #[test]
    fn f2_renames_the_edited_file_keeping_its_unsaved_changes() {
        for full_screen in [false, true] {
            let (mut app, dir) =
                app_with_files("editor_rename", &[("a.txt", b"one\n"), ("b.txt", b"x")]);
            app.run_action(Action::Edit).unwrap();
            app.editor.as_mut().unwrap().full_screen = full_screen;
            app.editor_key(KeyCode::End, KeyModifiers::NONE).unwrap();
            keys(&mut app, " two");
            app.editor_key(KeyCode::F(2), KeyModifiers::NONE).unwrap();
            match &app.dialog {
                Dialog::Rename { field, .. } => assert_eq!(field.text(), "a.txt"),
                _ => panic!("no Rename dialog"),
            }
            app.cancel_dialog();

            rename_edited_file_to(&mut app, "c.txt");
            assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
            assert!(!dir.join("a.txt").exists());
            // Renamed, not saved: the file still has the old text.
            assert_eq!(std::fs::read(dir.join("c.txt")).unwrap(), b"one\n");
            let editor = app.editor.as_ref().unwrap();
            assert_eq!(editor.path, dir.join("c.txt"));
            assert_eq!(editor.lines(), ["one two"]);
            assert!(editor.is_modified());
            assert_eq!(editor.cursor(), crate::editor::Pos::new(0, 7));
            assert_eq!(editor.full_screen, full_screen);
            let left = &app.left;
            assert_eq!(left.entries[left.selected].name, "c.txt");
            // Undo still knows the edits; saving writes the new name.
            app.editor_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
                .unwrap();
            assert_eq!(app.editor.as_ref().unwrap().lines(), ["one "]);
            app.editor_key(KeyCode::Char('y'), KeyModifiers::CONTROL)
                .unwrap();
            app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
                .unwrap();
            assert_eq!(std::fs::read(dir.join("c.txt")).unwrap(), b"one two\n");
            assert!(!dir.join("a.txt").exists());
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn renaming_the_edited_file_onto_another_is_refused() {
        let (mut app, dir) =
            app_with_files("editor_rename_taken", &[("a.txt", b"a"), ("b.txt", b"b")]);
        app.run_action(Action::Edit).unwrap();
        keys(&mut app, "x");
        rename_edited_file_to(&mut app, "b.txt");
        assert!(app.error_dialog.take().unwrap().contains("already exists"));
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.path, dir.join("a.txt"));
        assert!(editor.is_modified());
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"b");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn after_a_rename_closing_returns_to_the_quick_view_of_the_new_name() {
        let (mut app, dir) = app_with_files("editor_rename_view", &[("a.txt", b"x")]);
        app.run_action(Action::View).unwrap();
        app.run_action(Action::Edit).unwrap();
        rename_edited_file_to(&mut app, "renamed.txt");
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.editor.is_none());
        assert!(app.quick_view);
        assert_eq!(app.left.preview_target(), Some(dir.join("renamed.txt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_f_key_bar_while_editing_has_what_the_editor_does() {
        let (mut app, dir) = app_with_files("editor_fn_keys", &[("a.txt", b"kot kot")]);
        app.run_action(Action::Edit).unwrap();
        let state = |app: &App, key: &str| {
            let fn_key = menu::FN_KEYS.iter().find(|k| k.key == key).unwrap();
            app.editor_fn_key(fn_key)
        };
        for key in ["F5", "F6", "F7", "F8"] {
            assert!(!state(&app, key).1, "{key} is dimmed");
        }
        for key in ["F1", "F2", "F9", "F10"] {
            assert!(state(&app, key).1, "{key} is active");
        }
        assert_eq!(state(&app, "F4"), ("Full", true));
        // Next only once there's something to look for.
        assert_eq!(state(&app, "F3"), ("Next", false));
        app.editor_key(KeyCode::Char('f'), KeyModifiers::CONTROL)
            .unwrap();
        assert_eq!(state(&app, "F3"), ("Next", true));
        keys(&mut app, "kot");
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert_eq!(state(&app, "F3"), ("Next", true));

        // Clicked: a dimmed key does nothing, the others what they say.
        app.click_editor_fn_key(Some(Action::Copy)).unwrap();
        assert!(app.job.is_none() && matches!(app.dialog, Dialog::None));
        app.click_editor_fn_key(Some(Action::View)).unwrap();
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.selected_text().as_deref(), Some("kot"));
        app.click_editor_fn_key(Some(Action::Edit)).unwrap();
        assert!(app.editor.as_ref().unwrap().full_screen);
        app.click_editor_fn_key(Some(Action::Rename)).unwrap();
        assert!(matches!(app.dialog, Dialog::Rename { .. }));

        // File > Rename renames the edited file too, not the pane's entry.
        app.dialog = Dialog::None;
        assert!(app.action_enabled(Action::Rename));
        app.run_action(Action::Rename).unwrap();
        let edited = app.editor.as_ref().unwrap().path.clone();
        assert!(matches!(&app.dialog, Dialog::Rename { src, .. } if *src == edited));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Gives `path` (a file or a directory) a modification time of its own,
    /// `seconds` from now: a change the panes notice, with no waiting.
    fn touch(path: &Path, seconds: u64) {
        let at = std::time::SystemTime::now() + Duration::from_secs(seconds);
        let mut options = std::fs::OpenOptions::new();
        options.write(true);
        // Windows opens a directory only with backup semantics.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        // Unix opens a directory read-only, which is all futimens needs.
        #[cfg(unix)]
        if path.is_dir() {
            options.write(false).read(true);
        }
        options.open(path).unwrap().set_modified(at).unwrap();
    }

    #[test]
    fn a_changed_directory_is_listed_again_keeping_cursor_and_marks() {
        let (mut app, dir) = app_with_files(
            "refresh_changed",
            &[("b.txt", b"b"), ("c.txt", b"c"), ("d.txt", b"d")],
        );
        select(&mut app, "c.txt");
        app.left.marked.insert("d.txt".to_string());
        app.left.marked.insert("b.txt".to_string());
        // Unchanged: nothing is read (a stand-in entry would vanish).
        app.left.entries.push(app.left.entries[1].clone());
        let listed = app.left.entries.len();
        app.refresh_from_disk();
        assert_eq!(app.left.entries.len(), listed, "no change, no reload");
        app.left.entries.pop();

        std::fs::write(dir.join("a.txt"), "new").unwrap();
        std::fs::remove_file(dir.join("b.txt")).unwrap();
        touch(&dir, 10);
        app.refresh_from_disk();
        let names: Vec<&str> = app.left.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(
            names.contains(&"a.txt") && !names.contains(&"b.txt"),
            "{names:?}"
        );
        assert_eq!(app.left.entries[app.left.selected].name, "c.txt");
        assert_eq!(
            app.left.marked,
            std::collections::HashSet::from(["d.txt".to_string()])
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn listings_follow_the_disk_under_dialogs_and_the_menu() {
        let (mut app, dir) = app_with_files("refresh_dialog", &[("a.txt", b"a")]);
        app.request_mkdir();
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        touch(&dir, 10);
        app.refresh_from_disk();
        assert!(app.left.entries.iter().any(|e| e.name == "b.txt"));
        assert!(matches!(app.dialog, Dialog::TextInput { .. }), "still open");
        app.cancel_dialog();

        app.open_menu_at(2);
        std::fs::write(dir.join("c.txt"), "c").unwrap();
        touch(&dir, 20);
        app.refresh_from_disk();
        assert!(app.left.entries.iter().any(|e| e.name == "c.txt"));
        assert!(app.menu_open && app.menu_category == 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quick_search_goes_on_from_its_match_after_a_reload() {
        let (mut app, dir) = app_with_files(
            "refresh_quick_search",
            &[("kot.txt", b"k"), ("pies.txt", b"p"), ("zebra.txt", b"z")],
        );
        app.run_action(Action::QuickSearch).unwrap();
        app.quick_search_push('p');
        assert_eq!(app.left.entries[app.left.selected].name, "pies.txt");
        // A file listed before it shifts every row.
        std::fs::write(dir.join("aaa.txt"), "a").unwrap();
        touch(&dir, 10);
        app.refresh_from_disk();
        assert_eq!(app.left.entries[app.left.selected].name, "pies.txt");
        assert_eq!(app.quick_search.as_deref(), Some("p"));
        app.quick_search_push('i');
        assert_eq!(app.left.entries[app.left.selected].name, "pies.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_vanished_directory_under_a_dialog_is_left_with_the_note_held_back() {
        let (mut app, dir) = app_with_files("refresh_gone_dialog", &[("a.txt", b"a")]);
        app.left.change_dir(&dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/x.txt"), "x").unwrap();
        app.left.reload().unwrap();
        select(&mut app, "x.txt");
        app.run_action(Action::Delete).unwrap();
        assert!(matches!(app.dialog, Dialog::Confirm { .. }));
        std::fs::remove_dir_all(dir.join("sub")).unwrap();
        app.refresh_from_disk();
        assert_eq!(app.left.shown_path(), dir, "moved up at once");
        assert!(app.error_dialog.is_none(), "but no popup over the dialog");
        app.cancel_dialog();
        app.refresh_from_disk();
        assert!(app.error_dialog.take().unwrap().contains("is gone"));

        // MkDir confirmed in a directory moved away under it would land a
        // level up: the pane waits for it to close.
        std::fs::create_dir(dir.join("sub")).unwrap();
        app.left.change_dir(&dir.join("sub")).unwrap();
        app.request_mkdir();
        std::fs::remove_dir_all(dir.join("sub")).unwrap();
        app.refresh_from_disk();
        assert_eq!(app.left.shown_path(), dir.join("sub"));
        app.cancel_dialog();
        app.refresh_from_disk();
        assert_eq!(app.left.shown_path(), dir);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_directory_that_is_gone_sends_its_pane_up_saying_so_once() {
        let (mut app, dir) = app_with_files("refresh_gone", &[("a.txt", b"a")]);
        let gone = dir.join("sub").join("deeper");
        std::fs::create_dir_all(&gone).unwrap();
        app.left.change_dir(&gone).unwrap();
        std::fs::remove_dir_all(dir.join("sub")).unwrap();
        app.refresh_from_disk();
        // Up past every directory that went with it.
        assert_eq!(app.left.shown_path(), dir);
        assert!(!app.should_quit);
        assert!(app.error_dialog_is_notice);
        assert!(app.error_dialog.take().unwrap().contains("is gone"));
        app.refresh_from_disk();
        assert!(app.error_dialog.is_none(), "said once");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_quick_view_follows_a_file_that_changes() {
        let (mut app, dir) = app_with_files("refresh_preview", &[("a.txt", b"kot\n")]);
        app.run_action(Action::View).unwrap();
        app.preview_focus = true;
        assert!(app.open_preview_find());
        app.preview_find_key(KeyCode::Char('k'), KeyModifiers::NONE);
        let read = |app: &App| match preview::build_preview(app.active_pane_ref()) {
            preview::PreviewContent::Text(lines) => lines,
            _ => panic!("not text"),
        };
        // Asked again, the same text comes back without reading the file.
        let first = read(&app);
        assert!(std::sync::Arc::ptr_eq(&first, &read(&app)));
        // Unchanged, the search stays.
        app.refresh_from_disk();
        assert!(app.preview_find.is_some());

        std::fs::write(dir.join("a.txt"), "pies\n").unwrap();
        touch(&dir.join("a.txt"), 10);
        app.refresh_from_disk();
        assert_eq!(read(&app)[0], "pies");
        assert!(app.preview_find.is_none(), "a search in the old text goes");
        assert!(app.quick_view);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// File > Save As, `name` typed over what the field offers.
    fn save_as(app: &mut App, name: &str) {
        app.run_action(Action::SaveAs).unwrap();
        while matches!(&app.dialog, Dialog::TextInput { field, .. } if !field.text().is_empty()) {
            app.dialog_field_backspace();
        }
        type_text(app, name);
        app.confirm_dialog().unwrap();
    }

    #[test]
    fn save_as_writes_a_new_file_and_goes_on_with_it() {
        let (mut app, dir) = app_with_files("editor_save_as", &[("a.txt", b"one\r\ntwo\r\n")]);
        app.run_action(Action::Edit).unwrap();
        app.editor_key(KeyCode::End, KeyModifiers::NONE).unwrap();
        keys(&mut app, "!");
        app.run_action(Action::SaveAs).unwrap();
        match &app.dialog {
            Dialog::TextInput {
                kind: TextInputKind::SaveAs,
                field,
                ..
            } => assert_eq!(field.text(), "a.txt"),
            _ => panic!("no Save As dialog"),
        }
        app.cancel_dialog();
        // Relative: next to the file; the line endings come along.
        save_as(&mut app, "sub/b.txt");
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.path, dir.join("sub/b.txt"));
        assert!(!editor.is_modified());
        assert_eq!(
            std::fs::read(dir.join("sub/b.txt")).unwrap(),
            b"one!\r\ntwo\r\n"
        );
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"one\r\ntwo\r\n");
        // A name that's taken: asked first; No (the default) leaves it.
        save_as(&mut app, &dir.join("a.txt").display().to_string());
        assert!(matches!(app.dialog, Dialog::ConfirmSaveAs { .. }));
        assert!(app.dialog_cancel_focused);
        app.cancel_dialog();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"one\r\ntwo\r\n");
        // A directory that isn't there: an error, nothing changes.
        save_as(&mut app, "nowhere/c.txt");
        assert!(app.error_dialog.take().is_some());
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("sub/b.txt"));
        // Into the listed directory: the cursor goes onto it.
        save_as(&mut app, "../d.txt");
        assert_eq!(app.left.entries[app.left.selected].name, "d.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_as_understands_a_home_path() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let (app, dir) = app_with_files("editor_save_as_home", &[("a.txt", b"x")]);
        let mut app = app;
        app.run_action(Action::Edit).unwrap();
        assert_eq!(app.save_as_target("~/x.txt"), Some(home.join("x.txt")));
        assert_eq!(app.save_as_target("y.txt"), Some(dir.join("y.txt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn new_file(app: &mut App, name: &str) {
        app.run_action(Action::NewFile).unwrap();
        type_text(app, name);
        app.confirm_dialog().unwrap();
    }

    #[test]
    fn new_file_makes_an_empty_file_whatever_the_editor() {
        for builtin in [true, false] {
            let (mut app, dir) = app_with_files("new_file_on_disk", &[("a.txt", b"x")]);
            app.builtin_editor = builtin;
            new_file(&mut app, "b.txt");
            assert!(app.editor.is_none());
            assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn open_editor_starts_an_untitled_text_saved_where_the_user_is() {
        let (mut app, dir) = app_with_files("open_editor", &[("a.txt", b"x")]);
        app.builtin_editor = false;
        app.run_action(Action::View).unwrap();
        app.run_action(Action::OpenEditor).unwrap();
        let editor = app
            .editor
            .as_ref()
            .expect("the built-in editor all the same");
        assert!(editor.untitled && !editor.is_modified());
        assert_eq!(editor.file_name(), "Untitled");
        assert!(!app.quick_view && !app.list_focus);
        // Untouched, it closes without a word (back to the quick view).
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.editor.is_none() && matches!(app.dialog, Dialog::None));
        assert!(app.quick_view);

        // Typed in, closing asks; Save there asks for a name.
        app.run_action(Action::OpenEditor).unwrap();
        keys(&mut app, "ala");
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.dialog_is_unsaved_changes());
        app.activate_unsaved_button();
        match &app.dialog {
            Dialog::TextInput {
                kind: TextInputKind::SaveAs,
                field,
                ..
            } => assert_eq!(field.text(), "untitled.txt"),
            _ => panic!("no Save As dialog"),
        }
        app.cancel_dialog();
        // F2 has no file to rename: it names it, as Save As.
        app.editor_key(KeyCode::F(2), KeyModifiers::NONE).unwrap();
        assert!(matches!(
            app.dialog,
            Dialog::TextInput {
                kind: TextInputKind::SaveAs,
                ..
            }
        ));
        app.cancel_dialog();
        // Ctrl+S: a name, relative to the active pane's directory.
        app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
            .unwrap();
        while matches!(&app.dialog, Dialog::TextInput { field, .. } if !field.text().is_empty()) {
            app.dialog_field_backspace();
        }
        type_text(&mut app, "notes.md");
        app.confirm_dialog().unwrap();
        assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"ala\n");
        let editor = app.editor.as_ref().unwrap();
        assert!(!editor.untitled && !editor.is_modified());
        assert_eq!(editor.path, dir.join("notes.md"));
        // Now a file like any other: Ctrl+S just saves.
        keys(&mut app, "!");
        app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(matches!(app.dialog, Dialog::None));
        assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"ala!\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn open_editor_over_unsaved_changes_asks_first_and_a_taken_name_too() {
        let (mut app, dir) = app_with_files("open_editor_over", &[("a.txt", b"x")]);
        app.run_action(Action::Edit).unwrap();
        keys(&mut app, "y");
        app.run_action(Action::OpenEditor).unwrap();
        assert!(app.dialog_is_unsaved_changes());
        app.cancel_dialog();
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
        app.run_action(Action::OpenEditor).unwrap();
        app.step_unsaved_focus(true);
        app.activate_unsaved_button();
        assert!(app.editor.as_ref().unwrap().untitled);
        keys(&mut app, "new");
        app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
            .unwrap();
        while matches!(&app.dialog, Dialog::TextInput { field, .. } if !field.text().is_empty()) {
            app.dialog_field_backspace();
        }
        type_text(&mut app, "a.txt");
        app.confirm_dialog().unwrap();
        assert!(matches!(app.dialog, Dialog::ConfirmSaveAs { .. }));
        app.cancel_dialog();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"x");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An untitled editor with text typed in, and the unsaved-changes
    /// prompt's Save pressed for `then`: Save As is up, `name` typed in it.
    fn untitled_saved_as_for(app: &mut App, then: impl FnOnce(&mut App), name: &str) {
        app.run_action(Action::OpenEditor).unwrap();
        keys(app, "draft");
        then(app);
        assert!(app.dialog_is_unsaved_changes(), "asked first");
        app.activate_unsaved_button();
        assert!(matches!(
            app.dialog,
            Dialog::TextInput {
                kind: TextInputKind::SaveAs,
                ..
            }
        ));
        while matches!(&app.dialog, Dialog::TextInput { field, .. } if !field.text().is_empty()) {
            app.dialog_field_backspace();
        }
        type_text(app, name);
        app.confirm_dialog().unwrap();
    }

    #[test]
    fn saved_through_save_as_the_prompts_action_carries_on() {
        // Close.
        let (mut app, dir) = app_with_files("carry_on_close", &[("a.txt", b"x"), ("b.txt", b"b")]);
        untitled_saved_as_for(
            &mut app,
            |app| app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap(),
            "one.txt",
        );
        assert_eq!(std::fs::read(dir.join("one.txt")).unwrap(), b"draft\n");
        assert!(app.editor.is_none(), "closed once saved");
        // Quit.
        untitled_saved_as_for(
            &mut app,
            |app| app.run_action(Action::Quit).unwrap(),
            "two.txt",
        );
        assert!(dir.join("two.txt").exists() && app.should_quit);
        app.should_quit = false;
        // Open Editor again: a fresh untitled one.
        untitled_saved_as_for(
            &mut app,
            |app| app.run_action(Action::OpenEditor).unwrap(),
            "three.txt",
        );
        let editor = app.editor.as_ref().unwrap();
        assert!(editor.untitled && !editor.is_modified());
        app.editor = None;
        // F4 on another file, from the list.
        untitled_saved_as_for(
            &mut app,
            |app| {
                app.toggle_editor_focus();
                select(app, "b.txt");
                app.run_action(Action::Edit).unwrap();
            },
            "four.txt",
        );
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("b.txt"));
        // F3 from the list: the quick view.
        app.editor = None;
        untitled_saved_as_for(
            &mut app,
            |app| {
                app.toggle_editor_focus();
                app.run_action(Action::View).unwrap();
            },
            "five.txt",
        );
        assert!(app.editor.is_none() && app.quick_view);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelling_the_save_as_the_prompt_asked_for_stops_it_all() {
        let (mut app, dir) = app_with_files("carry_on_cancel", &[("a.txt", b"x")]);
        app.run_action(Action::OpenEditor).unwrap();
        keys(&mut app, "draft");
        app.run_action(Action::Quit).unwrap();
        app.activate_unsaved_button();
        app.cancel_dialog();
        assert!(!app.should_quit);
        assert!(app.editor.as_ref().unwrap().is_modified());
        // Nothing left over to carry on with a later, unrelated Save As.
        app.run_action(Action::SaveAs).unwrap();
        type_text(&mut app, "x");
        app.confirm_dialog().unwrap();
        assert!(!app.should_quit && app.editor.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn f4_on_a_file_the_editor_wont_take_leaves_the_edited_one_alone() {
        let (mut app, dir) =
            app_with_files("edit_refused", &[("a.txt", b"x"), ("bin.dat", b"\0\x01")]);
        app.run_action(Action::View).unwrap();
        app.run_action(Action::Edit).unwrap();
        keys(&mut app, "y");
        app.toggle_editor_focus();
        select(&mut app, "bin.dat");
        app.run_action(Action::Edit).unwrap();
        assert!(matches!(app.dialog, Dialog::None), "nothing asked");
        assert!(app.error_dialog.take().is_some());
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.lines(), ["yx"]);
        assert!(editor.is_modified());
        // Closing still goes back to the quick view F4 replaced.
        app.editor.as_mut().unwrap().mark_saved();
        app.escape();
        assert!(app.editor.is_none() && app.quick_view);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn f4_on_the_list_with_the_external_editor_setting_runs_it() {
        let (mut app, dir) =
            app_with_files("edit_external_beside", &[("a.txt", b"x"), ("b.txt", b"b")]);
        app.run_action(Action::OpenEditor).unwrap();
        keys(&mut app, "draft");
        app.builtin_editor = false;
        app.toggle_editor_focus();
        select(&mut app, "b.txt");
        app.run_action(Action::Edit).unwrap();
        assert!(matches!(
            app.external_request,
            Some(ExternalRequest::Edit(_))
        ));
        assert!(matches!(app.dialog, Dialog::None));
        let editor = app.editor.as_ref().unwrap();
        assert!(editor.untitled && editor.is_modified());
        assert!(app.list_focus);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_renamed_directory_with_the_edited_file_in_it_is_noted_with_the_new_path() {
        let (mut app, dir) = app_with_files("rename_edited_dir", &[("a.txt", b"x")]);
        std::fs::write(dir.join("sub/in.txt"), "in").unwrap();
        app.left.change_dir(&dir.join("sub")).unwrap();
        select(&mut app, "in.txt");
        app.run_action(Action::Edit).unwrap();
        app.left.change_dir(&dir).unwrap();
        app.toggle_editor_focus();
        select(&mut app, "sub");
        app.run_action(Action::Rename).unwrap();
        while matches!(&app.dialog, Dialog::Rename { field, .. } if !field.text().is_empty()) {
            app.dialog_field_backspace();
        }
        type_text(&mut app, "moved");
        app.confirm_dialog().unwrap();
        let note = app.error_dialog.take().unwrap();
        assert!(
            note.contains(&dir.join("moved").join("in.txt").display().to_string()),
            "{note}"
        );
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("sub/in.txt"));
        assert!(
            !app.editor.as_ref().unwrap().is_modified(),
            "its text is still on disk"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_move_job_taking_the_edited_file_is_noted() {
        let (mut app, dir) = app_with_files("move_job_edited", &[("a.txt", b"x")]);
        app.right = Pane::new(dir.join("sub"), false).unwrap();
        app.run_action(Action::Move).unwrap();
        // Opened while the Move was being set up (it runs on, in the
        // background).
        app.editor = Some(Editor::open(&dir.join("a.txt")).unwrap());
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(dir.join("sub/a.txt").exists());
        let note = app.error_dialog.take().unwrap();
        assert!(note.contains("renamed to"), "{note}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn save_as_keeps_a_private_file_private_and_asks_about_a_dangling_link() {
        use std::os::unix::fs::PermissionsExt;
        let (mut app, dir) = app_with_files("save_as_private", &[(".env", b"KEY=1")]);
        std::fs::set_permissions(dir.join(".env"), std::fs::Permissions::from_mode(0o600)).unwrap();
        app.left.reload().unwrap();
        select(&mut app, ".env");
        app.run_action(Action::Edit).unwrap();
        save_as(&mut app, "copy.env");
        let mode = std::fs::metadata(dir.join("copy.env"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
        std::os::unix::fs::symlink(dir.join("nowhere/x"), dir.join("link")).unwrap();
        save_as(&mut app, "link");
        assert!(matches!(app.dialog, Dialog::ConfirmSaveAs { .. }));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_app_editor_saves_through_a_temp_file_and_pce_in_place() {
        use std::os::unix::fs::MetadataExt;
        let (mut app, dir) = app_with_files("save_kinds", &[("a.txt", b"x")]);
        let inode = || std::fs::metadata(dir.join("a.txt")).unwrap().ino();
        let before = inode();
        app.run_action(Action::Edit).unwrap();
        keys(&mut app, "y");
        app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
            .unwrap();
        assert_ne!(inode(), before, "the safe save: a new file renamed over");
        let mut pce = App::editor_only(Editor::open(&dir.join("a.txt")).unwrap()).unwrap();
        let before = inode();
        pce.editor_key(KeyCode::Char('z'), KeyModifiers::NONE)
            .unwrap();
        pce.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
            .unwrap();
        assert_eq!(inode(), before, "pce: the same file, written over");
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"zyx");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pce_without_a_current_directory_needs_a_full_path() {
        let mut app = App::editor_only(Editor::untitled()).unwrap();
        let gone = std::env::temp_dir().join("pc_test_no_such_dir_at_all");
        app.left = Pane::unlisted(gone.clone());
        app.right = Pane::unlisted(gone);
        assert_eq!(app.save_as_target("notes.txt"), None);
        let full = std::env::temp_dir().join("notes.txt");
        assert_eq!(app.save_as_target(&full.display().to_string()), Some(full));
    }

    #[test]
    fn pce_saves_an_untitled_text_where_it_was_started() {
        let mut app = App::editor_only(Editor::untitled()).unwrap();
        let cwd = env::current_dir().unwrap();
        assert_eq!(app.save_as_target("notes.txt"), Some(cwd.join("notes.txt")));
        // Untouched, closing it just ends the program.
        app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.should_quit && matches!(app.dialog, Dialog::None));
    }

    #[test]
    fn esc_closes_the_quick_view_once_nothing_else_is_left_to_clear() {
        let (mut app, dir) = app_with_files("esc_quick_view", &[("a.txt", b"kot\n")]);
        app.run_action(Action::View).unwrap();
        app.preview_focus = true;
        app.open_preview_find();
        app.preview_find_key(KeyCode::Char('k'), KeyModifiers::NONE);
        app.preview_find_key(KeyCode::Enter, KeyModifiers::NONE);
        app.command_line = "ls".to_string();
        app.escape();
        assert!(
            app.preview_find
                .as_ref()
                .unwrap()
                .text
                .selection()
                .is_none()
        );
        assert_eq!(app.command_line, "ls");
        app.escape();
        assert_eq!(app.command_line, "");
        assert!(app.quick_view);
        app.escape();
        assert!(!app.quick_view && !app.preview_focus);
        // From the listing too.
        app.run_action(Action::View).unwrap();
        app.escape();
        assert!(!app.quick_view);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_finished_job_whose_pane_has_gone_does_not_end_the_program() {
        let dir =
            std::env::temp_dir().join(format!("pc_test_job_pane_gone_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        std::fs::write(dir.join("src/a"), "x").unwrap();
        let mut app = app_with_panes(&dir.join("src"), &dir.join("dest"));
        select(&mut app, "a");
        app.request_copy();
        app.confirm_dialog().unwrap();
        while !app.job.as_ref().unwrap().is_finished() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::remove_dir_all(dir.join("dest")).unwrap();
        app.poll_job().unwrap();
        assert!(!app.should_quit);
        assert!(app.error_dialog.take().unwrap().contains("right pane"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_bare_cd_as_home() {
        assert_eq!(parse_cd_argument("cd"), dirs::home_dir());
        assert_eq!(parse_cd_argument("cd "), dirs::home_dir());
        assert_eq!(parse_cd_argument("cd ~"), dirs::home_dir());
    }

    #[test]
    fn parses_cd_with_path() {
        assert_eq!(parse_cd_argument("cd /tmp"), Some(PathBuf::from("/tmp")));
        assert_eq!(
            parse_cd_argument("cd some/relative/dir"),
            Some(PathBuf::from("some/relative/dir"))
        );
    }

    #[test]
    fn parses_cd_with_home_relative_path() {
        let expected = dirs::home_dir().map(|home| home.join("projects"));
        assert_eq!(parse_cd_argument("cd ~/projects"), expected);
    }

    /// Left: a directory with `pack.zip` (`top.txt`, `sub/inner.txt`) and a
    /// plain `top.txt` of its own; right: an empty `out`.
    fn app_with_zip(name: &str) -> (App, PathBuf) {
        let dir = fs_ops::test_dir(name);
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("out")).unwrap();
        std::fs::write(dir.join("left/top.txt"), "on disk").unwrap();
        crate::archive::tests::zip_with(
            &dir.join("left/pack.zip"),
            &[("top.txt", b"zipped top"), ("sub/inner.txt", b"inner")],
        );
        let app = app_with_panes(&dir.join("left"), &dir.join("out"));
        (app, dir)
    }

    #[test]
    fn enter_opens_an_archive_and_dot_dot_leaves_it_on_the_file() {
        let (mut app, dir) = app_with_zip("pc_test_archive_enter");
        select(&mut app, "pack.zip");
        assert!(app.action_enabled(Action::Open));
        enter(&mut app, "pack.zip");
        assert!(app.left.in_archive());
        assert_eq!(app.left.shown_path(), dir.join("left/pack.zip"));
        assert_eq!(app.left.real_dir(), dir.join("left"));
        let names: Vec<_> = app.left.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..", "sub", "top.txt"]);
        let top = &app.left.entries[2];
        assert_eq!((top.size, top.is_executable), (10, false));

        select(&mut app, "sub");
        app.run_action(Action::Open).unwrap();
        assert_eq!(app.left.shown_path(), dir.join("left/pack.zip/sub"));
        select(&mut app, "..");
        app.run_action(Action::Open).unwrap();
        assert_eq!(app.left.selected_entry().unwrap().name, "sub");
        select(&mut app, "..");
        app.run_action(Action::Open).unwrap();
        assert!(!app.left.in_archive());
        assert_eq!(app.left.shown_path(), dir.join("left"));
        assert_eq!(app.left.selected_entry().unwrap().name, "pack.zip");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Left: `photos/` (two files, one in `photos/sub`) and `notes.txt`;
    /// right: `out/`, empty.
    fn app_for_pack(name: &str) -> (App, PathBuf) {
        let dir = fs_ops::test_dir(name);
        std::fs::create_dir_all(dir.join("left/photos/sub")).unwrap();
        std::fs::create_dir(dir.join("out")).unwrap();
        std::fs::write(dir.join("left/photos/a.jpg"), "aaa").unwrap();
        std::fs::write(dir.join("left/photos/sub/b.jpg"), "bb").unwrap();
        std::fs::write(dir.join("left/notes.txt"), "notes").unwrap();
        let app = app_with_panes(&dir.join("left"), &dir.join("out"));
        (app, dir)
    }

    fn pack_dialog(app: &App) -> &PackDialog {
        match &app.dialog {
            Dialog::Pack(pack) => pack,
            _ => panic!("no Pack dialog"),
        }
    }

    #[test]
    fn pack_makes_the_archive_in_place_and_puts_the_cursor_on_it() {
        let (mut app, dir) = app_for_pack("pc_test_app_pack");
        select(&mut app, "photos");
        assert!(app.action_enabled(Action::Pack));
        app.run_action(Action::Pack).unwrap();
        let pack = pack_dialog(&app);
        assert_eq!(pack.field.text(), "photos.zip");
        assert_eq!(pack.dest_dir, dir.join("left"));
        // Down onto the formats, Right to tar.gz: the name follows.
        assert!(app.pack_dialog_key(KeyCode::Down));
        assert!(app.pack_dialog_key(KeyCode::Down));
        assert!(app.pack_dialog_key(KeyCode::Up));
        assert!(app.pack_dialog_key(KeyCode::Right));
        assert_eq!(pack_dialog(&app).field.text(), "photos.tar.gz");
        // Enter there packs.
        app.activate_dialog_button().unwrap();
        assert!(app.job.is_some());
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert!(app.status_message.starts_with("Compressed 1 item(s) into"));
        let selected = app.left.selected_entry().unwrap();
        assert_eq!(selected.name, "photos.tar.gz");
        let archive = crate::archive::index(&dir.join("left/photos.tar.gz"), None).unwrap();
        assert_eq!(
            archive.read_prefix("photos/sub/b.jpg", 10, None).unwrap(),
            b"bb"
        );
        assert_eq!(app.pack_format, Format::TarGz);
        // Nothing went into the other pane, nor is anything half-done left.
        assert_eq!(std::fs::read_dir(dir.join("out")).unwrap().count(), 0);
        assert!(!crate::pack::partial_path(&dir.join("left/photos.tar.gz")).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_other_pane_on_the_same_directory_shows_the_new_archive_too() {
        let (mut app, dir) = app_for_pack("pc_test_app_pack_same_dir");
        app.right = Pane::new(dir.join("left"), false).unwrap();
        app.right.select_name("notes.txt");
        select(&mut app, "photos");
        app.run_action(Action::Pack).unwrap();
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert_eq!(app.left.selected_entry().unwrap().name, "photos.zip");
        assert!(app.right.entries.iter().any(|e| e.name == "photos.zip"));
        // Its cursor stays where it was.
        assert_eq!(app.right.selected_entry().unwrap().name, "notes.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn several_marked_are_named_after_their_directory_and_the_format_is_remembered() {
        let config = own_settings_dir("pack");
        let (mut app, dir) = app_for_pack("pc_test_app_pack_marked");
        for name in ["photos", "notes.txt"] {
            select(&mut app, name);
            app.active_pane().toggle_mark_selected();
        }
        // The cursor on "..": the marks still count.
        select(&mut app, "..");
        assert!(app.action_enabled(Action::Pack));
        app.run_action(Action::Pack).unwrap();
        assert_eq!(pack_dialog(&app).field.text(), "left.zip");
        assert_eq!(pack_dialog(&app).items.len(), 2);
        app.focus_dialog_field();
        app.pack_dialog_key(KeyCode::Down);
        app.pack_dialog_key(KeyCode::Left);
        // Left from zip goes round to tar.gz, the other of the two.
        assert_eq!(pack_dialog(&app).field.text(), "left.tar.gz");
        app.pack_dialog_key(KeyCode::Down);
        app.activate_dialog_button().unwrap();
        wait_for_job(&mut app);
        let archive = crate::archive::index(&dir.join("left/left.tar.gz"), None).unwrap();
        assert!(archive.is_dir("photos") && archive.list("").unwrap().count() == 2);
        assert!(app.left.marked.is_empty());

        // The next run, tar.gz is what's offered first.
        let mut again = app_with_panes(&dir.join("left"), &dir.join("out"));
        again.left.select_name("notes.txt");
        again.run_action(Action::Pack).unwrap();
        assert_eq!(pack_dialog(&again).field.text(), "notes.txt.tar.gz");
        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Everything marked, the archive of an earlier run among it: that one
    /// is what's replaced, after asking, and never goes into the new one.
    #[test]
    fn packing_all_in_place_leaves_the_old_archive_out_of_the_new() {
        let (mut app, dir) = app_for_pack("pc_test_app_pack_all");
        let target = dir.join("left/left.zip");
        std::fs::write(&target, "the old archive").unwrap();
        app.left.reload().unwrap();
        for name in ["photos", "left.zip", "notes.txt"] {
            select(&mut app, name);
            app.active_pane().toggle_mark_selected();
        }
        app.run_action(Action::Pack).unwrap();
        assert_eq!(pack_dialog(&app).field.text(), "left.zip");
        app.confirm_dialog().unwrap();
        assert!(pack_dialog(&app).overwrite, "replacing it is asked first");
        app.toggle_dialog_focus();
        app.activate_dialog_button().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert!(app.status_message.starts_with("Compressed 2 item(s) into"));
        let archive = crate::archive::index(&target, None).unwrap();
        let mut names: Vec<String> = archive
            .list("")
            .unwrap()
            .map(|item| item.name().to_string())
            .collect();
        names.sort();
        assert_eq!(names, ["notes.txt", "photos"]);
        assert_eq!(app.left.selected_entry().unwrap().name, "left.zip");
        let left: Vec<_> = app.left.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(left, ["..", "photos", "left.zip", "notes.txt"]);

        // A marked file that isn't an archive of that format is never
        // replaced by one that leaves it out.
        for name in ["photos", "notes.txt"] {
            select(&mut app, name);
            app.active_pane().toggle_mark_selected();
        }
        app.run_action(Action::Pack).unwrap();
        if let Dialog::Pack(pack) = &mut app.dialog {
            pack.field = TextField::new("notes.txt".to_string());
        }
        app.confirm_dialog().unwrap();
        assert!(
            app.error_dialog
                .take()
                .unwrap()
                .contains("what's being compressed")
        );
        assert!(!pack_dialog(&app).overwrite && app.job.is_none());
        assert_eq!(std::fs::read(dir.join("left/notes.txt")).unwrap(), b"notes");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pack_is_greyed_out_on_dot_dot_alone_but_not_by_the_quick_view() {
        let (mut app, dir) = app_for_pack("pc_test_app_pack_greyed");
        select(&mut app, "..");
        assert!(!app.action_enabled(Action::Pack));
        app.run_action(Action::Pack).unwrap();
        assert!(matches!(app.dialog, Dialog::None));

        // The quick view covers the other pane, which Pack doesn't need.
        select(&mut app, "notes.txt");
        app.run_action(Action::View).unwrap();
        assert!(app.quick_view);
        assert!(app.action_enabled(Action::Pack));
        app.run_action(Action::Pack).unwrap();
        assert_eq!(pack_dialog(&app).field.text(), "notes.txt.zip");
        assert!(app.error_dialog.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn packing_onto_an_existing_file_asks_and_only_overwrite_replaces_it() {
        let (mut app, dir) = app_for_pack("pc_test_app_pack_overwrite");
        let target = dir.join("left/notes.txt.zip");
        std::fs::write(&target, "old").unwrap();
        app.left.reload().unwrap();
        select(&mut app, "notes.txt");
        app.run_action(Action::Pack).unwrap();
        app.activate_dialog_button().unwrap();
        assert!(pack_dialog(&app).overwrite, "asks first");
        assert!(app.job.is_none());
        assert!(app.dialog_cancel_focused, "Cancel is the default");
        // Enter from the name never overwrites.
        app.focus_dialog_field();
        app.activate_dialog_button().unwrap();
        assert!(pack_dialog(&app).overwrite && app.job.is_none());
        // Editing the name is a new question.
        type_text(&mut app, "x");
        assert!(!pack_dialog(&app).overwrite);
        app.dialog_field_backspace();
        app.activate_dialog_button().unwrap();
        assert!(pack_dialog(&app).overwrite);
        // Cancel leaves the old file.
        app.activate_dialog_button().unwrap();
        assert!(matches!(app.dialog, Dialog::None));
        assert_eq!(std::fs::read(&target).unwrap(), b"old");

        app.run_action(Action::Pack).unwrap();
        app.activate_dialog_button().unwrap();
        app.toggle_dialog_focus();
        app.activate_dialog_button().unwrap();
        wait_for_job(&mut app);
        let archive = crate::archive::index(&target, None).unwrap();
        assert_eq!(
            archive.read_prefix("notes.txt", 10, None).unwrap(),
            b"notes"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_name_that_would_replace_what_is_packed_is_refused() {
        let (mut app, dir) = app_for_pack("pc_test_app_pack_itself");
        select(&mut app, "notes.txt");
        app.run_action(Action::Pack).unwrap();
        app.dialog_field_end();
        for _ in 0..".zip".len() {
            app.dialog_field_backspace();
        }
        app.activate_dialog_button().unwrap();
        assert!(
            app.error_dialog
                .take()
                .unwrap()
                .contains("what's being compressed")
        );
        assert!(matches!(app.dialog, Dialog::Pack(_)), "kept, to correct");
        for bad in ["", "sub/x.zip"] {
            app.dialog = Dialog::Pack(PackDialog::new(
                vec![("notes.txt".to_string(), dir.join("left/notes.txt"))],
                dir.join("left"),
                "",
                Format::Zip,
            ));
            if let Dialog::Pack(pack) = &mut app.dialog {
                pack.field = TextField::new(bad.to_string());
            }
            app.activate_dialog_button().unwrap();
            assert!(app.error_dialog.take().is_some(), "{bad:?}");
            assert!(app.job.is_none());
        }
        assert_eq!(std::fs::read(dir.join("left/notes.txt")).unwrap(), b"notes");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_writes_into_or_changes_an_archive() {
        let (mut app, dir) = app_with_zip("pc_test_archive_read_only");
        enter(&mut app, "pack.zip");
        select(&mut app, "top.txt");
        app.active_pane().toggle_mark_selected();
        select(&mut app, "top.txt");
        for action in [
            Action::Rename,
            Action::Move,
            Action::MkDir,
            Action::NewFile,
            Action::Edit,
            Action::Delete,
            Action::DeletePermanently,
            Action::RenameSelected,
            Action::Extract,
            Action::Pack,
        ] {
            assert!(!app.action_enabled(action), "{action:?} greyed out");
            app.run_action(action).unwrap();
            assert!(
                matches!(app.dialog, Dialog::None),
                "{action:?} opened nothing"
            );
            assert!(app.error_dialog.take().is_some(), "{action:?} says why");
        }
        assert!(app.editor.is_none());
        // The real file of the same name is untouched.
        assert_eq!(std::fs::read(dir.join("left/top.txt")).unwrap(), b"on disk");

        // Nor into an archive in the other pane.
        app.toggle_active();
        std::fs::write(dir.join("out/x.txt"), "x").unwrap();
        app.right.reload().unwrap();
        app.right.select_name("x.txt");
        for action in [Action::Copy, Action::Move] {
            assert!(!app.action_enabled(action));
            app.run_action(action).unwrap();
            assert!(matches!(app.dialog, Dialog::None));
            assert!(app.error_dialog.take().is_some());
        }
        // Pack writes beside what it packs, not into the other pane.
        assert!(app.action_enabled(Action::Pack));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn f5_in_an_archive_copies_out_and_asks_before_overwriting() {
        let (mut app, dir) = app_with_zip("pc_test_archive_copy_out");
        enter(&mut app, "pack.zip");
        select(&mut app, "sub");
        assert!(app.action_enabled(Action::Copy));
        app.run_action(Action::Copy).unwrap();
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            std::fs::read(dir.join("out/sub/inner.txt")).unwrap(),
            b"inner"
        );

        // Marked items, one of them already there: asked first.
        select(&mut app, "sub");
        app.active_pane().toggle_mark_selected();
        select(&mut app, "top.txt");
        app.active_pane().toggle_mark_selected();
        app.run_action(Action::Copy).unwrap();
        app.confirm_dialog().unwrap();
        assert_eq!(overwrite_conflicts(&app), Some(vec!["sub".to_string()]));
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert_eq!(
            std::fs::read(dir.join("out/top.txt")).unwrap(),
            b"zipped top"
        );
        assert!(app.left.marked.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extract_gives_an_archive_of_one_directory_as_that_directory() {
        let dir = fs_ops::test_dir("pc_test_archive_extract_one_dir");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("out")).unwrap();
        crate::archive::tests::zip_with(
            &dir.join("left/Zlecenie.zip"),
            &[("Zlecenie/a.txt", b"a"), ("Zlecenie/sub/b.txt", b"b")],
        );
        let mut app = app_with_panes(&dir.join("left"), &dir.join("out"));
        select(&mut app, "Zlecenie.zip");
        app.run_action(Action::Extract).unwrap();
        settle(&mut app);
        let Dialog::Transfer(transfer) = &app.dialog else {
            panic!("the Copy dialog, as Extract");
        };
        assert_eq!(
            transfer.field.text(),
            dir.join("left").join("Zlecenie").display().to_string()
        );
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            std::fs::read(dir.join("left/Zlecenie/a.txt")).unwrap(),
            b"a"
        );
        assert_eq!(
            std::fs::read(dir.join("left/Zlecenie/sub/b.txt")).unwrap(),
            b"b"
        );
        assert!(!dir.join("left/Zlecenie/Zlecenie").exists());
        assert_eq!(app.left.selected_entry().unwrap().name, "Zlecenie");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extract_gives_an_archive_of_one_file_as_that_file() {
        let dir = fs_ops::test_dir("pc_test_archive_extract_one_file");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("out")).unwrap();
        crate::archive::tests::zip_with(&dir.join("left/notes.txt.zip"), &[("notes.txt", b"n")]);
        let mut app = app_with_panes(&dir.join("left"), &dir.join("out"));
        select(&mut app, "notes.txt.zip");
        app.run_action(Action::Extract).unwrap();
        settle(&mut app);
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(std::fs::read(dir.join("left/notes.txt")).unwrap(), b"n");
        assert_eq!(app.left.selected_entry().unwrap().name, "notes.txt");

        // There already: asked about as Copy would, Cancel first.
        std::fs::write(dir.join("left/notes.txt"), "mine").unwrap();
        select(&mut app, "notes.txt.zip");
        app.run_action(Action::Extract).unwrap();
        settle(&mut app);
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            overwrite_conflicts(&app),
            Some(vec!["notes.txt".to_string()])
        );
        assert!(app.dialog_cancel_focused, "Cancel is the default");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn f5_on_an_archive_file_copies_the_file_and_extract_unpacks_it() {
        let (mut app, dir) = app_with_zip("pc_test_archive_extract");
        select(&mut app, "pack.zip");
        app.run_action(Action::Copy).unwrap();
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert_eq!(
            std::fs::read(dir.join("out/pack.zip")).unwrap(),
            std::fs::read(dir.join("left/pack.zip")).unwrap()
        );

        // Extract unpacks it beside itself, the cursor then on what came
        // out.
        assert!(app.action_enabled(Action::Extract));
        app.run_action(Action::Extract).unwrap();
        settle(&mut app);
        let Dialog::Transfer(transfer) = &app.dialog else {
            panic!("the Copy dialog, as Extract");
        };
        assert_eq!(
            transfer.field.text(),
            dir.join("left").join("pack").display().to_string()
        );
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            std::fs::read(dir.join("left/pack/top.txt")).unwrap(),
            b"zipped top"
        );
        assert_eq!(
            std::fs::read(dir.join("left/pack/sub/inner.txt")).unwrap(),
            b"inner"
        );
        assert!(!dir.join("out/pack").exists(), "not into the other pane");
        assert_eq!(app.left.selected_entry().unwrap().name, "pack");

        // Again: the directory is there, so it asks — Cancel first.
        std::fs::write(dir.join("left/pack/top.txt"), "changed").unwrap();
        std::fs::write(dir.join("left/pack/mine.txt"), "mine").unwrap();
        select(&mut app, "pack.zip");
        app.run_action(Action::Extract).unwrap();
        settle(&mut app);
        app.confirm_dialog().unwrap();
        assert_eq!(overwrite_conflicts(&app), Some(vec!["pack".to_string()]));
        assert!(app.dialog_cancel_focused, "Cancel is the default");
        app.activate_dialog_button().unwrap();
        assert!(matches!(app.dialog, Dialog::None) && app.job.is_none());
        assert_eq!(
            std::fs::read(dir.join("left/pack/top.txt")).unwrap(),
            b"changed"
        );
        // Extract into it: what the archive has is replaced, the rest stays.
        app.run_action(Action::Extract).unwrap();
        settle(&mut app);
        app.confirm_dialog().unwrap();
        app.toggle_dialog_focus();
        app.activate_dialog_button().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            std::fs::read(dir.join("left/pack/top.txt")).unwrap(),
            b"zipped top"
        );
        assert_eq!(
            std::fs::read(dir.join("left/pack/mine.txt")).unwrap(),
            b"mine"
        );
        assert_eq!(app.left.selected_entry().unwrap().name, "pack");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extract_never_goes_into_a_file_of_its_name() {
        let (mut app, dir) = app_with_zip("pc_test_archive_extract_file");
        std::fs::write(dir.join("left/pack"), "a file").unwrap();
        app.left.reload().unwrap();
        select(&mut app, "pack.zip");
        app.run_action(Action::Extract).unwrap();
        settle(&mut app);
        app.confirm_dialog().unwrap();
        assert!(
            app.error_dialog
                .take()
                .unwrap()
                .contains("is a file, not a directory")
        );
        let Dialog::Transfer(transfer) = &app.dialog else {
            panic!("kept, to correct");
        };
        assert!(transfer.editing && transfer.overwrite.is_none());
        assert!(app.job.is_none());
        assert_eq!(std::fs::read(dir.join("left/pack")).unwrap(), b"a file");
        // Another path does.
        app.dialog_field_insert('2');
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert!(dir.join("left/pack2/sub/inner.txt").is_file());
        assert_eq!(app.left.selected_entry().unwrap().name, "pack2");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A tar.xz goes as a zip does: Extract beside it, Enter, F5 and F3.
    #[test]
    fn a_tar_xz_is_extracted_entered_copied_from_and_viewed() {
        let dir = fs_ops::test_dir("pc_test_archive_txz");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("out")).unwrap();
        let regular = tar::EntryType::Regular;
        crate::archive::tests::tar_as(
            &dir.join("left/pack.tar.xz"),
            crate::archive::Format::TarXz,
            &[
                ("top.txt", regular, b"xz top"),
                ("sub/inner.txt", regular, b"inner"),
            ],
        );
        let mut app = app_with_panes(&dir.join("left"), &dir.join("out"));
        select(&mut app, "pack.tar.xz");
        assert!(app.action_enabled(Action::Extract));
        app.run_action(Action::Extract).unwrap();
        settle(&mut app);
        let Dialog::Transfer(transfer) = &app.dialog else {
            panic!("the Copy dialog, as Extract");
        };
        assert_eq!(
            transfer.field.text(),
            dir.join("left").join("pack").display().to_string()
        );
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            std::fs::read(dir.join("left/pack/top.txt")).unwrap(),
            b"xz top"
        );
        assert_eq!(
            std::fs::read(dir.join("left/pack/sub/inner.txt")).unwrap(),
            b"inner"
        );

        enter(&mut app, "pack.tar.xz");
        assert!(app.left.in_archive());
        select(&mut app, "sub");
        app.run_action(Action::Copy).unwrap();
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            std::fs::read(dir.join("out/sub/inner.txt")).unwrap(),
            b"inner"
        );

        select(&mut app, "top.txt");
        app.run_action(Action::View).unwrap();
        assert!(matches!(
            settled_preview(&app),
            preview::PreviewContent::Text(lines) if lines[0] == "xz top"
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// F3 on a single compressed file shows what it unpacks to — even with
    /// the external pager set, which would get the raw bytes — and a damaged
    /// one says so; a big one is searched only as far as it was unpacked.
    #[test]
    fn f3_on_a_single_xz_or_gz_shows_it_decompressed() {
        let dir = fs_ops::test_dir("pc_test_single_compressed_view");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("right")).unwrap();
        let json = b"{\n  \"name\": \"pc\"\n}\n";
        std::fs::write(
            dir.join("left/x.json.xz"),
            crate::archive::tests::xz_of(json),
        )
        .unwrap();
        let mut two = crate::archive::tests::gz_of(b"first member\n");
        two.extend(crate::archive::tests::gz_of(b"second member\n"));
        std::fs::write(dir.join("left/x.txt.gz"), &two).unwrap();
        let whole = crate::archive::tests::gz_of(&vec![b'a'; 100_000]);
        std::fs::write(dir.join("left/cut.txt.gz"), &whole[..whole.len() / 2]).unwrap();
        let big: Vec<u8> = (0..300_000u32)
            .flat_map(|n| format!("row {n}\n").into_bytes())
            .collect();
        std::fs::write(
            dir.join("left/big.log.xz"),
            crate::archive::tests::xz_of(&big),
        )
        .unwrap();
        let mut app = app_with_panes(&dir.join("left"), &dir.join("right"));
        app.internal_preview = false;

        select(&mut app, "x.json.xz");
        app.run_action(Action::View).unwrap();
        assert!(app.quick_view && app.external_request.is_none());
        let preview::PreviewContent::Text(lines) = settled_preview(&app) else {
            panic!("text");
        };
        assert_eq!(*lines.lines, ["{", "  \"name\": \"pc\"", "}"]);
        assert_eq!(
            preview::compressed_kind(&app.left),
            Some(crate::archive::Compressed::Xz)
        );

        select(&mut app, "x.txt.gz");
        let preview::PreviewContent::Text(lines) = settled_preview(&app) else {
            panic!("text");
        };
        assert_eq!(*lines.lines, ["first member", "second member"]);
        // Find searches the text unpacked, all of it.
        assert!(app.ensure_preview_find());
        assert!(!app.preview_find.as_ref().unwrap().truncated);

        select(&mut app, "cut.txt.gz");
        app.sync_preview_scroll();
        let preview::PreviewContent::Error(message) = settled_preview(&app) else {
            panic!("an error");
        };
        assert!(message.contains("damaged or cut short"), "{message}");

        select(&mut app, "big.log.xz");
        app.sync_preview_scroll();
        let preview::PreviewContent::Text(lines) = settled_preview(&app) else {
            panic!("text");
        };
        assert_eq!(lines[0], "row 0");
        assert!(lines.len() < 300_000, "only the first megabyte");
        assert!(app.ensure_preview_find());
        assert!(app.preview_find.as_ref().unwrap().truncated);

        // The quick view open, F3 on a plain file closes it rather than
        // leaving it there under the pager; then F3 is the pager again.
        std::fs::write(dir.join("left/plain.txt"), "plain\n").unwrap();
        app.left.reload().unwrap();
        select(&mut app, "plain.txt");
        app.run_action(Action::View).unwrap();
        assert!(!app.quick_view && app.external_request.is_none());
        app.run_action(Action::View).unwrap();
        assert!(!app.quick_view && app.external_request.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Enter on a single compressed file says F3 shows it, in a note (not
    /// an error), and goes nowhere; a tar.xz still opens as an archive,
    /// and in an archive a .gz gets no such note (F3 there doesn't unpack).
    #[test]
    fn enter_on_a_single_xz_or_gz_says_f3_views_it() {
        let dir = fs_ops::test_dir("pc_test_single_compressed_enter");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("right")).unwrap();
        std::fs::write(
            dir.join("left/data.json.xz"),
            crate::archive::tests::xz_of(b"{}"),
        )
        .unwrap();
        crate::archive::tests::tar_as(
            &dir.join("left/pack.tar.xz"),
            crate::archive::Format::TarXz,
            &[("inner.txt.gz", tar::EntryType::Regular, b"not really gz")],
        );
        let mut app = app_with_panes(&dir.join("left"), &dir.join("right"));

        enter(&mut app, "data.json.xz");
        assert_eq!(
            app.error_dialog.take().as_deref(),
            Some(
                "data.json.xz is a single compressed file: F3 views it, File > Decompress unpacks it"
            )
        );
        assert!(app.error_dialog_is_notice);
        assert!(app.external_request.is_none());
        assert_eq!(app.left.shown_path(), dir.join("left"));

        enter(&mut app, "pack.tar.xz");
        assert!(app.left.in_archive());
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        enter(&mut app, "inner.txt.gz");
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(preview::compressed_kind(&app.left), None);
        // Nor is it decompressed there: the archive is read-only.
        assert!(!app.action_enabled(Action::Extract));
        assert!(app.ruled_out(Action::Extract).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// File > Decompress on `data.json.xz` / `notes.txt.gz`: the Copy
    /// dialog beside it, `data.json` written by a job (the source kept, its
    /// modified time carried over), the cursor on it; there already, asked
    /// about as Copy would, Cancel first; a directory in the way refused.
    #[test]
    fn decompress_writes_a_single_compressed_file_beside_it() {
        let dir = fs_ops::test_dir("pc_test_decompress_single");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("right")).unwrap();
        let xz = crate::archive::tests::xz_of(b"{\"a\": 1}");
        std::fs::write(dir.join("left/data.json.xz"), &xz).unwrap();
        std::fs::write(
            dir.join("left/Notes.TXT.GZ"),
            crate::archive::tests::gz_of(b"notes"),
        )
        .unwrap();
        std::fs::write(dir.join("left/plain.txt"), "plain").unwrap();
        let when = std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(dir.join("left/data.json.xz"))
            .unwrap()
            .set_modified(when)
            .unwrap();
        let mut app = app_with_panes(&dir.join("left"), &dir.join("right"));

        select(&mut app, "plain.txt");
        assert!(!app.action_enabled(Action::Extract));
        select(&mut app, "data.json.xz");
        assert!(app.action_enabled(Action::Extract));
        app.run_action(Action::Extract).unwrap();
        let Dialog::Transfer(transfer) = &app.dialog else {
            panic!("the Copy dialog, as Decompress");
        };
        assert_eq!(transfer.kind, DialogKind::Extract);
        assert_eq!(
            transfer.field.text(),
            dir.join("left").join("data.json").display().to_string()
        );
        assert!(!app.dialog_cancel_focused);
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            std::fs::read(dir.join("left/data.json")).unwrap(),
            b"{\"a\": 1}"
        );
        assert_eq!(std::fs::read(dir.join("left/data.json.xz")).unwrap(), xz);
        assert_eq!(
            std::fs::metadata(dir.join("left/data.json"))
                .unwrap()
                .modified()
                .unwrap(),
            std::fs::metadata(dir.join("left/data.json.xz"))
                .unwrap()
                .modified()
                .unwrap()
        );
        assert_eq!(app.left.selected_entry().unwrap().name, "data.json");
        let status = app.status_message.clone();
        assert!(status.starts_with("Decompressed "), "{status}");

        // There already: asked about as Copy would, Cancel first; Overwrite
        // replaces it with what's decompressed.
        std::fs::write(dir.join("left/data.json"), "mine").unwrap();
        select(&mut app, "data.json.xz");
        app.run_action(Action::Extract).unwrap();
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            overwrite_conflicts(&app),
            Some(vec!["data.json".to_string()])
        );
        assert!(app.dialog_cancel_focused, "Cancel is the default");
        assert_eq!(std::fs::read(dir.join("left/data.json")).unwrap(), b"mine");
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert_eq!(
            std::fs::read(dir.join("left/data.json")).unwrap(),
            b"{\"a\": 1}"
        );

        // Case doesn't matter for the suffix; a directory in the way is
        // refused, the field kept to change.
        std::fs::create_dir(dir.join("left/Notes.TXT")).unwrap();
        app.left.reload().unwrap();
        select(&mut app, "Notes.TXT.GZ");
        app.run_action(Action::Extract).unwrap();
        app.confirm_dialog().unwrap();
        let error = app.error_dialog.take().expect("an error");
        assert!(error.contains("is a directory"), "{error}");
        assert!(app.job.is_none());
        assert!(
            matches!(app.dialog, Dialog::Transfer(_)),
            "kept, to correct"
        );
        app.dialog_field_end();
        type_text(&mut app, ".txt");
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(
            std::fs::read(dir.join("left/Notes.TXT.txt")).unwrap(),
            b"notes"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A damaged .gz decompresses to nothing: the error says so and no
    /// partial file is left.
    #[test]
    fn decompress_of_a_damaged_single_gz_leaves_nothing() {
        let dir = fs_ops::test_dir("pc_test_decompress_damaged_app");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("right")).unwrap();
        let text: Vec<u8> = (0..20_000u32)
            .flat_map(|n| format!("line {n}\n").into_bytes())
            .collect();
        let whole = crate::archive::tests::gz_of(&text);
        std::fs::write(dir.join("left/log.gz"), &whole[..whole.len() - 4]).unwrap();
        let mut app = app_with_panes(&dir.join("left"), &dir.join("right"));
        select(&mut app, "log.gz");
        app.run_action(Action::Extract).unwrap();
        app.confirm_dialog().unwrap();
        wait_for_job(&mut app);
        let error = app.error_dialog.take().expect("an error");
        assert!(error.contains("damaged or cut short"), "{error}");
        let names: Vec<_> = std::fs::read_dir(dir.join("left"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["log.gz"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A tar.gz with its trailer cut off doesn't open as if whole: Enter
    /// says it's damaged and leaves the pane where it was.
    #[test]
    fn a_tar_gz_cut_short_says_it_is_damaged() {
        let dir = fs_ops::test_dir("pc_test_archive_cut_gz");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("right")).unwrap();
        let path = dir.join("left/pack.tar.gz");
        crate::archive::tests::tar_as(
            &path,
            crate::archive::Format::TarGz,
            &[("top.txt", tar::EntryType::Regular, b"top")],
        );
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() - 4]).unwrap();
        let mut app = app_with_panes(&dir.join("left"), &dir.join("right"));
        enter(&mut app, "pack.tar.gz");
        let error = app.error_dialog.take().expect("an error");
        assert!(error.contains("damaged or cut short"), "{error}");
        assert!(!app.left.in_archive());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_quick_view_shows_a_file_in_an_archive() {
        let (mut app, dir) = app_with_zip("pc_test_archive_view");
        // Even with the external pager setting: no file on disk to give it.
        app.internal_preview = false;
        enter(&mut app, "pack.zip");
        select(&mut app, "top.txt");
        app.run_action(Action::View).unwrap();
        assert!(app.quick_view && app.external_request.is_none());
        assert!(matches!(
            settled_preview(&app),
            preview::PreviewContent::Text(lines) if lines[0] == "zipped top"
        ));
        select(&mut app, "sub");
        assert!(matches!(
            preview::build_preview(&app.left),
            preview::PreviewContent::Directory(entries) if entries[0].name == "inner.txt"
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cd_inside_an_archive_counts_it_as_a_level() {
        let (mut app, dir) = app_with_zip("pc_test_archive_cd");
        enter(&mut app, "pack.zip");
        let cd = |app: &mut App, to: &str| {
            app.command_line = format!("cd {to}");
            assert!(app.submit_command_line());
            assert!(app.external_request.is_none());
        };
        cd(&mut app, "sub");
        assert_eq!(app.left.shown_path(), dir.join("left/pack.zip/sub"));
        cd(&mut app, "nope");
        assert!(app.error_dialog.take().is_some());
        assert_eq!(app.left.shown_path(), dir.join("left/pack.zip/sub"));
        cd(&mut app, "../..");
        assert!(!app.left.in_archive());
        assert_eq!(app.left.shown_path(), dir.join("left"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_archive_that_turns_unreadable_is_left_saying_why() {
        let (mut app, dir) = app_with_zip("pc_test_archive_broken");
        enter(&mut app, "pack.zip");
        std::fs::write(dir.join("left/pack.zip"), "not a zip any more").unwrap();
        app.refresh_from_disk();
        // Listed as it was until it's been read again.
        assert!(app.left.in_archive());
        app.poll_archive().unwrap();
        settle(&mut app);
        assert!(app.error_dialog.take().is_some());
        assert!(!app.left.in_archive());
        assert_eq!(app.left.selected_entry().unwrap().name, "pack.zip");
        // Opening it again just says it can't.
        app.run_action(Action::Open).unwrap();
        settle(&mut app);
        assert!(app.error_dialog.take().is_some());
        assert_eq!(app.left.shown_path(), dir.join("left"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_archive_is_read_in_the_background_and_esc_gives_up_on_it() {
        let (mut app, dir) = app_with_zip("pc_test_archive_loading");
        let (indexer, gate) = gated_indexer();
        app.indexer = indexer;
        select(&mut app, "pack.zip");
        app.run_action(Action::Open).unwrap();
        // Reading: the box shows, the pane hasn't moved.
        assert!(app.archive_load.is_some());
        assert!(app.something_open());
        assert!(!app.left.in_archive());
        app.poll_archive().unwrap();
        assert!(app.archive_load.is_some(), "still reading");

        // Esc: back on the archive file, and what comes later is dropped.
        app.cancel_archive_load();
        assert!(app.archive_load.is_none());
        gate.send(()).unwrap();
        for _ in 0..20 {
            app.poll_archive().unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!app.left.in_archive());
        assert_eq!(app.left.selected_entry().unwrap().name, "pack.zip");
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);

        // Again, waited for this time: in, as Enter always went.
        app.run_action(Action::Open).unwrap();
        assert!(app.archive_load.is_some());
        gate.send(()).unwrap();
        settle(&mut app);
        assert!(app.left.in_archive());
        assert_eq!(app.left.shown_path(), dir.join("left/pack.zip"));
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_archive_index_for_a_pane_that_moved_on_is_dropped() {
        let (mut app, dir) = app_with_zip("pc_test_archive_stale");
        let (indexer, gate) = gated_indexer();
        app.indexer = indexer;
        select(&mut app, "pack.zip");
        app.run_action(Action::Open).unwrap();
        assert!(app.archive_load.is_some());
        // Something else moved the cursor (a refresh, say) meanwhile.
        select(&mut app, "top.txt");
        let generation = app.archive_generation;
        app.poll_archive().unwrap();
        assert!(app.archive_load.is_none(), "given up");
        assert!(app.archive_generation > generation);
        gate.send(()).unwrap();
        settle(&mut app);
        assert!(!app.left.in_archive());
        assert_eq!(app.left.selected_entry().unwrap().name, "top.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_archive_indexed_before_opens_at_once() {
        let (mut app, dir) = app_with_zip("pc_test_archive_cached");
        enter(&mut app, "pack.zip");
        select(&mut app, "..");
        app.run_action(Action::Open).unwrap();
        assert!(!app.left.in_archive());
        // Held back for good: only the cache can open it now.
        let (indexer, _gate) = gated_indexer();
        app.indexer = indexer;
        select(&mut app, "pack.zip");
        app.run_action(Action::Open).unwrap();
        assert!(app.archive_load.is_none(), "no Reading box");
        assert!(app.left.in_archive());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_archive_keeps_its_listing_until_read_again() {
        let (mut app, dir) = app_with_zip("pc_test_archive_reindex");
        enter(&mut app, "pack.zip");
        select(&mut app, "top.txt");
        let (indexer, gate) = gated_indexer();
        app.indexer = indexer;
        crate::archive::tests::zip_with(
            &dir.join("left/pack.zip"),
            &[
                ("top.txt", b"zipped top, longer now"),
                ("new.txt", b"new"),
                ("sub/inner.txt", b"inner"),
            ],
        );
        app.refresh_from_disk();
        app.poll_archive().unwrap();
        let names = |app: &App| -> Vec<String> {
            app.left.entries.iter().map(|e| e.name.clone()).collect()
        };
        assert_eq!(names(&app), ["..", "sub", "top.txt"], "as it was");
        assert!(app.reading_in_background());
        gate.send(()).unwrap();
        settle(&mut app);
        assert_eq!(names(&app), ["..", "sub", "new.txt", "top.txt"]);
        assert_eq!(app.left.selected_entry().unwrap().name, "top.txt");
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// F3 while a rewritten tar is indexed again: its old index finds
    /// entries by their place, now another entry's — refused, not shown,
    /// and the file itself once the new index is there.
    #[test]
    fn the_quick_view_never_shows_another_entry_while_reindexing() {
        let dir = fs_ops::test_dir("pc_test_archive_view_reindex");
        let path = dir.join("pack.tar");
        let regular = tar::EntryType::Regular;
        crate::archive::tests::tar_with(
            &path,
            false,
            &[("a.txt", regular, b"AAA"), ("b.txt", regular, b"BBB")],
        );
        let mut app = app_with_panes(&dir, &dir);
        enter(&mut app, "pack.tar");
        let (indexer, gate) = gated_indexer();
        app.indexer = indexer;
        // Rewritten: a.txt is the second entry now (and the file longer,
        // so it shows as changed within one tick of the clock too).
        crate::archive::tests::tar_with(
            &path,
            false,
            &[
                ("b.txt", regular, b"BBB"),
                ("a.txt", regular, b"AAA"),
                ("c.txt", regular, b"C"),
            ],
        );
        app.refresh_from_disk();
        app.poll_archive().unwrap();
        assert!(app.reading_in_background(), "indexed again");
        select(&mut app, "a.txt");
        app.run_action(Action::View).unwrap();
        app.sync_preview_scroll();
        match settled_preview(&app) {
            preview::PreviewContent::Error(message) => assert!(message.contains("changed")),
            preview::PreviewContent::Text(lines) => panic!("shown: {lines:?}"),
            _ => panic!("neither text nor an error"),
        }
        gate.send(()).unwrap();
        settle(&mut app);
        assert_eq!(app.left.selected_entry().unwrap().name, "a.txt");
        assert!(matches!(
            settled_preview(&app),
            preview::PreviewContent::Text(lines) if lines[0] == "AAA"
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_quick_view_stops_reading_a_file_it_moved_away_from() {
        let dir = fs_ops::test_dir("pc_test_archive_view_cancel");
        let big = vec![b'x'; 8 * 1024 * 1024];
        crate::archive::tests::tar_with(
            &dir.join("pack.tar.gz"),
            true,
            &[
                ("big.bin", tar::EntryType::Regular, &big),
                ("last.txt", tar::EntryType::Regular, b"the last"),
            ],
        );
        let mut app = app_with_panes(&dir, &dir);
        enter(&mut app, "pack.tar.gz");
        select(&mut app, "last.txt");
        app.run_action(Action::View).unwrap();
        app.sync_preview_scroll();
        assert!(matches!(
            settled_preview(&app),
            preview::PreviewContent::Text(lines) if lines[0] == "the last"
        ));
        // Kept: shown again without reading.
        assert!(matches!(
            preview::build_preview(&app.left),
            preview::PreviewContent::Text(_)
        ));
        assert!(!preview::is_loading());

        // A read under way for a file the cursor has left goes no further.
        select(&mut app, "big.bin");
        let _ = preview::build_preview(&app.left);
        select(&mut app, "..");
        app.sync_preview_scroll();
        assert!(!preview::is_loading());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_deleted_archive_sends_its_pane_back_to_the_directory() {
        let (mut app, dir) = app_with_zip("pc_test_archive_gone");
        enter(&mut app, "pack.zip");
        select(&mut app, "sub");
        app.run_action(Action::Open).unwrap();
        app.refresh_from_disk();
        assert!(app.left.in_archive(), "unchanged: stays");
        std::fs::remove_file(dir.join("left/pack.zip")).unwrap();
        app.refresh_from_disk();
        assert!(!app.left.in_archive());
        assert_eq!(app.left.shown_path(), dir.join("left"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn does_not_match_non_cd_commands() {
        assert_eq!(parse_cd_argument("cdiff a b"), None);
        assert_eq!(parse_cd_argument("ls -la"), None);
        assert_eq!(parse_cd_argument("echo cd"), None);
    }

    /// A repo-ish directory and an app on it whose left pane has a status
    /// as git would give it — never asked of git itself: no `poll_git`.
    fn app_in_repo(name: &str) -> (App, PathBuf) {
        let base = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src")).unwrap();
        for file in ["src/a.rs", "src/b.rs", "top.txt", "new.txt", "same.txt"] {
            std::fs::write(base.join(file), "x\n").unwrap();
        }
        let mut app = app_with_panes(&base, &base);
        let mut status = crate::git::parse_status(
            b"# branch.oid abc\0# branch.head main\0\
1 .M N... 1 1 1 a a src/a.rs\0\
1 MM N... 1 1 1 a a src/b.rs\0\
1 M. N... 1 1 1 a a top.txt\0\
1 .D N... 1 1 0 a a gone/x.rs\0\
1 D. N... 1 0 0 a 0 same.txt\0\
? same.txt\0\
? new.txt\0",
        );
        status.root = base.clone();
        app.left.git.set_view(&base, status, "");
        (app, base)
    }

    fn change_rows(app: &App) -> Vec<String> {
        app.left
            .changes
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|row| format!("{:?} {} {}", row.group, row.letter, row.path))
            .collect()
    }

    fn select_change(app: &mut App, group: crate::git_diff::Group, path: &str) {
        let changes = app.left.changes.as_mut().unwrap();
        changes.selected = changes
            .rows
            .iter()
            .position(|row| row.group == group && row.path == path)
            .unwrap();
    }

    /// F4 from the quick view of a row's diff, then closing the editor:
    /// the diff's quick view is back, as it is for a file entry.
    #[test]
    fn closing_the_editor_brings_back_the_quick_view_of_a_change() {
        let (mut app, base) = app_in_repo("pc_test_changes_edit_back");
        app.run_action(Action::GitChanges).unwrap();
        select_change(&mut app, crate::git_diff::Group::Changes, "src/a.rs");
        app.run_action(Action::View).unwrap();
        assert!(app.quick_view);
        app.run_action(Action::Edit).unwrap();
        assert!(app.editor.is_some() && !app.quick_view);
        app.run_action(Action::Close).unwrap();
        assert!(app.editor.is_none());
        assert!(app.left.in_changes());
        assert!(app.quick_view, "back to the diff F4 replaced");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn ctrl_g_lists_the_changes_and_esc_goes_back_to_the_same_place() {
        let (mut app, base) = app_in_repo("pc_test_changes_toggle");
        select(&mut app, "top.txt");
        let listed_at = app.left.selected;
        app.run_action(Action::GitChanges).unwrap();
        assert!(app.left.in_changes());
        assert_eq!(
            change_rows(&app),
            [
                "Staged D same.txt",
                "Staged M src/b.rs",
                "Staged M top.txt",
                "Changes D gone/x.rs",
                "Changes M src/a.rs",
                "Changes M src/b.rs",
                "Untracked ? new.txt",
                "Untracked ? same.txt",
            ]
        );
        // The keys move through the rows, not the listing behind them.
        app.left.move_down();
        app.left.move_to_bottom();
        app.left.toggle_mark_selected();
        assert_eq!(app.left.changes.as_ref().unwrap().selected, 7);
        assert_eq!(app.left.selected, listed_at);
        assert!(app.left.marked.is_empty());
        assert!(app.left.selected_entry().is_none());
        assert!(app.left.marked_items().is_empty());
        // What works on the listing is greyed out, and only says so.
        for action in [
            Action::Copy,
            Action::Move,
            Action::Pack,
            Action::MkDir,
            Action::QuickSearch,
            Action::SortBySize,
            Action::SelectFiles,
        ] {
            assert!(!app.action_enabled(action), "{action:?}");
        }
        assert!(app.action_enabled(Action::View));
        assert!(app.action_enabled(Action::Edit), "new.txt is there");
        // F2 stages and F8 discards the row instead.
        assert!(app.action_enabled(Action::Rename));
        assert!(app.action_enabled(Action::Delete));
        app.run_action(Action::MkDir).unwrap();
        assert!(matches!(app.dialog, Dialog::None));
        assert!(app.error_dialog.take().unwrap().contains("Ctrl+G"));
        // The other pane can't copy into the directory it hides either.
        app.active = Side::Right;
        assert!(!app.action_enabled(Action::Copy));
        assert!(app.ruled_out(Action::Copy).unwrap().contains("Git Changes"));
        assert_eq!(app.ruled_out(Action::Pack), None, "it packs in place");
        app.active = Side::Left;
        // F3 shows the diff in the quick view; Esc closes it first.
        app.run_action(Action::View).unwrap();
        assert!(app.quick_view);
        app.escape();
        assert!(!app.quick_view && app.left.in_changes());
        app.escape();
        assert!(!app.left.in_changes());
        assert_eq!(app.left.selected, listed_at);
        assert_eq!(app.left.real_dir(), base);
        // Ctrl+G again closes it too.
        app.run_action(Action::GitChanges).unwrap();
        app.run_action(Action::GitChanges).unwrap();
        assert!(!app.left.in_changes());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn enter_on_a_change_goes_to_its_file() {
        use crate::git_diff::Group;
        let (mut app, base) = app_in_repo("pc_test_changes_enter");
        app.run_action(Action::GitChanges).unwrap();
        select_change(&mut app, Group::Changes, "src/a.rs");
        app.run_action(Action::Open).unwrap();
        assert!(!app.left.in_changes());
        assert!(fs_ops::is_same_path(app.left.real_dir(), &base.join("src")));
        assert_eq!(app.left.selected_entry().unwrap().name, "a.rs");
        assert!(app.error_dialog.is_none());

        // A deleted file in a directory gone too: the nearest one there,
        // with a note.
        app.left.change_dir(&base).unwrap();
        let mut status = (*app.left.git.view.as_ref().unwrap().status).clone();
        status.root = base.clone();
        app.left.git.set_view(&base, status, "");
        app.run_action(Action::GitChanges).unwrap();
        select_change(&mut app, Group::Changes, "gone/x.rs");
        app.run_action(Action::Open).unwrap();
        assert!(!app.left.in_changes());
        assert!(fs_ops::is_same_path(app.left.real_dir(), &base));
        assert!(
            app.error_dialog
                .take()
                .unwrap()
                .contains("gone/x.rs is deleted")
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn ctrl_g_outside_a_repo_says_so_and_a_move_closes_the_view() {
        let (mut app, base) = app_in_repo("pc_test_changes_norepo");
        app.right.git = Default::default();
        app.active = Side::Right;
        app.run_action(Action::GitChanges).unwrap();
        assert!(!app.right.in_changes());
        assert_eq!(
            app.error_dialog.take().as_deref(),
            Some("Not a git repository")
        );
        assert!(app.error_dialog_is_notice);
        app.active = Side::Left;
        // Changing directory (cd, Alt+F1…) leaves the view.
        app.run_action(Action::GitChanges).unwrap();
        assert!(app.left.in_changes());
        app.left.change_dir(Path::new("src")).unwrap();
        assert!(!app.left.in_changes());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn without_git_ctrl_g_and_its_menu_item_say_git_not_found() {
        let (mut app, base) = app_in_repo("pc_test_changes_no_git");
        app.git_available = false;
        assert!(
            !app.action_enabled(Action::GitChanges),
            "greyed in the menu"
        );
        app.run_action(Action::GitChanges).unwrap();
        assert!(!app.left.in_changes());
        assert!(!app.left.git.is_waiting(), "git isn't asked");
        assert_eq!(app.error_dialog.take().as_deref(), Some("git not found"));
        assert!(app.error_dialog_is_notice);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn without_git_no_status_is_kept_or_asked_for() {
        let (mut app, base) = app_in_repo("pc_test_status_no_git");
        app.git_available = false;
        assert!(app.git_status, "the setting itself is on");
        assert!(!app.show_git());
        app.poll_git();
        assert!(app.left.git.view.is_none());
        assert!(!app.left.git.is_pending() && !app.right.git.is_pending());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn without_git_its_setting_cant_be_switched_and_stays_saved() {
        let config = own_settings_dir("no_git");
        let mut app = App::new().unwrap();
        app.git_available = false;
        assert!(app.git_status);
        app.run_action(Action::Settings).unwrap();
        let row = SettingItem::ALL
            .iter()
            .position(|item| *item == SettingItem::GitStatus)
            .unwrap();
        if let Dialog::Settings { selected, .. } = &mut app.dialog {
            *selected = row;
        }
        assert!(app.setting_disabled(SettingItem::GitStatus));
        app.settings_toggle_selected();
        app.settings_select_right();
        assert!(app.git_status, "not switched off");
        app.settings_save();
        let saved = std::fs::read_to_string(config.join("settings")).unwrap();
        assert!(saved.lines().any(|l| l == "git_status=true"), "{saved}");
        // Saved off, it stays off: nothing writes it either way.
        app.git_status = false;
        app.persist_settings();
        let mut app = App::new().unwrap();
        app.git_available = false;
        app.persist_settings();
        let saved = std::fs::read_to_string(config.join("settings")).unwrap();
        assert!(saved.lines().any(|l| l == "git_status=false"), "{saved}");
        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn ctrl_g_with_git_status_off_asks_git_just_for_the_view() {
        let base = std::env::temp_dir().join("pc_test_changes_setting_off");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut app = app_with_panes(&base, &base);
        app.git_status = false;
        app.poll_git();
        assert!(app.left.git.view.is_none() && !app.left.git.is_pending());
        app.run_action(Action::GitChanges).unwrap();
        assert!(app.error_dialog.is_none());
        assert!(app.left.in_changes(), "waiting for git");
        assert!(app.left.git.is_waiting());
        // The other pane asks nothing.
        assert!(!app.right.git.is_waiting());
        // A status there, as git gives it: the view keeps it; closed, it goes.
        let status = crate::git::RepoStatus {
            root: base.clone(),
            ..crate::git::parse_status(b"# branch.head main\0? n\0")
        };
        app.left.git = Default::default();
        app.left.git.set_view(&base, status, "");
        app.poll_git();
        assert!(app.left.in_changes());
        assert!(app.left.git.view.is_some());
        // Not handed to the other pane, which has none of its own.
        let view = app.left.git.view.clone().unwrap();
        app.right.share_git(&view);
        assert!(app.right.git.view.is_none());
        app.run_action(Action::GitChanges).unwrap();
        assert!(!app.left.in_changes());
        app.poll_git();
        assert!(app.left.git.view.is_none());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_changed_index_has_one_pane_ask_git_again_for_both() {
        let (mut app, base) = app_in_repo("pc_test_git_index_stamp");
        // Beside the listed directory, so it isn't listed anew.
        let git_dir = base.with_extension("git");
        std::fs::create_dir_all(&git_dir).unwrap();
        let index = git_dir.join("index");
        std::fs::write(&index, "one").unwrap();
        let status = (*app.left.git.view.as_ref().unwrap().status).clone();
        app.right.change_dir(&base.join("src")).unwrap();
        app.right.git.set_view(&base.join("src"), status, "src/");
        for pane in [&mut app.left, &mut app.right] {
            pane.git.watch(std::slice::from_ref(&index));
        }
        // Nothing changed: no git run.
        app.refresh_from_disk();
        assert!(!app.left.git.is_waiting() && !app.right.git.is_waiting());
        std::fs::write(&index, "two!").unwrap();
        app.refresh_from_disk();
        assert!(app.left.git.is_waiting());
        assert!(!app.right.git.is_waiting(), "takes the left pane's answer");
        std::fs::remove_dir_all(&base).unwrap();
        std::fs::remove_dir_all(&git_dir).unwrap();
    }

    #[test]
    fn f3_shows_the_diff_for_the_row_and_for_a_changed_file_in_the_listing() {
        use crate::git_diff::{DiffKind, Group};
        let (mut app, base) = app_in_repo("pc_test_changes_diff");
        // Git's own view, its `+` lines what's checked here.
        app.set_readable_diff(false);
        let request = |app: &App| {
            preview::diff_request(&app.left).map(|request| (request.kind, request.path))
        };
        // In the listing: a changed file against HEAD; a new one, an
        // unchanged one and a directory as before.
        select(&mut app, "top.txt");
        assert_eq!(request(&app), Some((DiffKind::Head, "top.txt".into())));
        for name in ["new.txt", "same.txt", "src"] {
            select(&mut app, name);
            assert_eq!(request(&app), None, "{name}");
        }
        // In the Changes view, each group its own; an MM file has two.
        app.run_action(Action::GitChanges).unwrap();
        app.quick_view = true;
        select_change(&mut app, Group::Staged, "src/b.rs");
        assert_eq!(request(&app), Some((DiffKind::Staged, "src/b.rs".into())));
        app.sync_preview_scroll();
        app.preview_scroll = 5;
        select_change(&mut app, Group::Changes, "src/b.rs");
        assert_eq!(request(&app), Some((DiffKind::Worktree, "src/b.rs".into())));
        app.sync_preview_scroll();
        assert_eq!(app.preview_scroll, 0, "another row, another diff");
        select_change(&mut app, Group::Untracked, "new.txt");
        assert_eq!(request(&app), Some((DiffKind::Untracked, "new.txt".into())));
        // An untracked file's diff is read from it, no git needed.
        match settled_preview(&app) {
            preview::PreviewContent::Diff(diff) => {
                assert_eq!(diff.lines, ["new file: new.txt", "@@ -0,0 +1,1 @@", "+x"]);
                assert_eq!((diff.added, diff.removed), (1, 0), "for the status line");
            }
            _ => panic!("not a diff"),
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Runs git in `dir` for a test, which fails if git does.
    fn git_in(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// A real repo for F2/F8 in the Changes view, with `committed` (path,
    /// text) in its first commit (none: no commit yet), and an app whose
    /// left pane has its status open as Git Changes. `None`, and the test
    /// skips, without git in `PATH`.
    fn real_repo(name: &str, committed: &[(&str, &str)]) -> Option<(App, PathBuf)> {
        let has_git = Command::new("git")
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|out| out.status.success());
        if !has_git {
            eprintln!("skipped: no git in PATH");
            return None;
        }
        let base = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        git_in(&base, &["init", "-q"]);
        // Byte for byte as written, on Windows too.
        git_in(&base, &["config", "core.autocrlf", "false"]);
        for (path, text) in committed {
            std::fs::write(base.join(path), text).unwrap();
        }
        if !committed.is_empty() {
            git_in(&base, &["add", "-A"]);
            git_in(
                &base,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    "--no-verify",
                    "-m",
                    "init",
                ],
            );
        }
        let mut app = app_with_panes(&base, &base);
        app.use_trash = false;
        Some((app, base))
    }

    /// The Changes view as git has it now, as if the pane's own status had
    /// just come (the cursor kept, or following a staged file).
    fn git_refresh(app: &mut App, base: &Path) {
        let fresh = crate::git::query(base).expect("a repo");
        if app.left.git.view.is_none() {
            let status = (*fresh.status).clone();
            app.left.git.set_view(base, status, &fresh.prefix);
        }
        if app.left.changes.is_none() {
            app.left.open_changes();
        }
        app.left.share_git(&fresh);
    }

    fn rows_now(app: &mut App, base: &Path) -> Vec<String> {
        git_refresh(app, base);
        change_rows(app)
    }

    fn read(base: &Path, path: &str) -> String {
        std::fs::read_to_string(base.join(path)).unwrap()
    }

    fn the_change_confirm(app: &App) -> &ChangeConfirm {
        match &app.dialog {
            Dialog::ConfirmChange(confirm) => confirm,
            _ => panic!("no confirm"),
        }
    }

    #[test]
    fn f8_discards_a_modified_and_a_deleted_file_and_cancel_keeps_them() {
        use crate::git_diff::{Group, RowAction};
        let Some((mut app, base)) = real_repo(
            "pc_test_git_discard",
            &[("a.txt", "one\n"), ("b.txt", "two\n")],
        ) else {
            return;
        };
        std::fs::write(base.join("a.txt"), "changed\n").unwrap();
        std::fs::remove_file(base.join("b.txt")).unwrap();
        assert_eq!(
            rows_now(&mut app, &base),
            ["Changes M a.txt", "Changes D b.txt"]
        );
        assert_eq!(app.changes_fn_key_label(Action::Delete), Some("Discard"));
        assert_eq!(app.changes_fn_key_label(Action::Rename), Some("Stage"));

        // Cancel, the default, does nothing.
        select_change(&mut app, Group::Changes, "a.txt");
        app.run_action(Action::Delete).unwrap();
        assert_eq!(the_change_confirm(&app).action, RowAction::Discard);
        assert!(app.dialog_cancel_focused);
        app.cancel_dialog();
        assert!(matches!(app.dialog, Dialog::None));
        assert_eq!(read(&base, "a.txt"), "changed\n");

        app.run_action(Action::Delete).unwrap();
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(read(&base, "a.txt"), "one\n");
        // The cursor stays where the row was: on the next one.
        assert_eq!(rows_now(&mut app, &base), ["Changes D b.txt"]);
        assert_eq!(app.left.selected_change().unwrap().path, "b.txt");

        app.run_action(Action::Delete).unwrap();
        app.confirm_dialog().unwrap();
        assert_eq!(read(&base, "b.txt"), "two\n");
        assert!(rows_now(&mut app, &base).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn f2_stages_and_unstages_and_the_cursor_follows_the_file() {
        use crate::git_diff::Group;
        let Some((mut app, base)) = real_repo("pc_test_git_stage", &[("a.txt", "one\n")]) else {
            return;
        };
        std::fs::write(base.join("a.txt"), "changed\n").unwrap();
        std::fs::write(base.join("new.txt"), "new\n").unwrap();
        assert_eq!(
            rows_now(&mut app, &base),
            ["Changes M a.txt", "Untracked ? new.txt"]
        );
        // A modified file staged, then unstaged, its text as it was.
        select_change(&mut app, Group::Changes, "a.txt");
        app.run_action(Action::Rename).unwrap();
        assert!(matches!(app.dialog, Dialog::None), "never asks");
        assert_eq!(
            rows_now(&mut app, &base),
            ["Staged M a.txt", "Untracked ? new.txt"]
        );
        let row = app.left.selected_change().unwrap();
        assert_eq!((row.group, row.path.as_str()), (Group::Staged, "a.txt"));
        assert_eq!(app.changes_fn_key_label(Action::Rename), Some("Unstage"));
        app.run_action(Action::Rename).unwrap();
        assert_eq!(
            rows_now(&mut app, &base),
            ["Changes M a.txt", "Untracked ? new.txt"]
        );
        assert_eq!(read(&base, "a.txt"), "changed\n");

        // An untracked file staged as added, and unstaged: untracked again.
        select_change(&mut app, Group::Untracked, "new.txt");
        app.run_action(Action::Rename).unwrap();
        assert_eq!(
            rows_now(&mut app, &base),
            ["Staged A new.txt", "Changes M a.txt"]
        );
        let row = app.left.selected_change().unwrap();
        assert_eq!((row.group, row.path.as_str()), (Group::Staged, "new.txt"));
        app.run_action(Action::Rename).unwrap();
        assert_eq!(
            rows_now(&mut app, &base),
            ["Changes M a.txt", "Untracked ? new.txt"]
        );
        let row = app.left.selected_change().unwrap();
        assert_eq!(
            (row.group, row.path.as_str()),
            (Group::Untracked, "new.txt")
        );
        assert_eq!(read(&base, "new.txt"), "new\n");
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn f2_unstages_an_added_file_before_the_first_commit() {
        use crate::git_diff::Group;
        let Some((mut app, base)) = real_repo("pc_test_git_unborn", &[]) else {
            return;
        };
        std::fs::write(base.join("first.txt"), "1\n").unwrap();
        git_in(&base, &["add", "first.txt"]);
        // Changed after it was added, too.
        std::fs::write(base.join("first.txt"), "2\n").unwrap();
        assert_eq!(
            rows_now(&mut app, &base),
            ["Staged A first.txt", "Changes M first.txt"]
        );
        select_change(&mut app, Group::Staged, "first.txt");
        app.run_action(Action::Rename).unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(rows_now(&mut app, &base), ["Untracked ? first.txt"]);
        assert_eq!(read(&base, "first.txt"), "2\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn f8_on_a_staged_file_goes_back_to_head_and_a_new_one_goes() {
        use crate::git_diff::{Group, RowAction};
        let Some((mut app, base)) = real_repo("pc_test_git_head", &[("a.txt", "one\n")]) else {
            return;
        };
        std::fs::write(base.join("a.txt"), "staged\n").unwrap();
        std::fs::write(base.join("added.txt"), "added\n").unwrap();
        git_in(&base, &["add", "a.txt", "added.txt"]);
        std::fs::write(base.join("a.txt"), "more\n").unwrap();
        assert_eq!(
            rows_now(&mut app, &base),
            ["Staged M a.txt", "Staged A added.txt", "Changes M a.txt"]
        );
        select_change(&mut app, Group::Staged, "a.txt");
        app.run_action(Action::Delete).unwrap();
        assert_eq!(the_change_confirm(&app).action, RowAction::DiscardStaged);
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(read(&base, "a.txt"), "one\n");
        assert_eq!(rows_now(&mut app, &base), ["Staged A added.txt"]);

        // Not in HEAD: deleted (the trash setting is off here) and out of
        // the index.
        select_change(&mut app, Group::Staged, "added.txt");
        assert_eq!(app.changes_fn_key_label(Action::Delete), Some("Delete"));
        app.run_action(Action::Delete).unwrap();
        let confirm = the_change_confirm(&app);
        assert_eq!(confirm.action, RowAction::DropNew);
        assert_eq!(confirm.delete_kind, DialogKind::Delete);
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert!(!base.join("added.txt").exists());
        assert!(rows_now(&mut app, &base).is_empty());

        // A staged rename: the new name goes, the old file is back.
        git_in(&base, &["mv", "a.txt", "renamed.txt"]);
        assert_eq!(rows_now(&mut app, &base), ["Staged R renamed.txt"]);
        select_change(&mut app, Group::Staged, "renamed.txt");
        app.run_action(Action::Delete).unwrap();
        assert_eq!(the_change_confirm(&app).action, RowAction::DropNew);
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert!(!base.join("renamed.txt").exists());
        assert_eq!(read(&base, "a.txt"), "one\n");
        assert!(rows_now(&mut app, &base).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn f8_deletes_an_untracked_file_as_the_trash_setting_says() {
        use crate::git_diff::{Group, RowAction};
        let Some((mut app, base)) = real_repo("pc_test_git_untracked", &[("a.txt", "one\n")])
        else {
            return;
        };
        std::fs::write(base.join("junk.txt"), "junk\n").unwrap();
        assert_eq!(rows_now(&mut app, &base), ["Untracked ? junk.txt"]);
        select_change(&mut app, Group::Untracked, "junk.txt");
        assert_eq!(app.changes_fn_key_label(Action::Delete), Some("Delete"));
        // With the trash setting on, F8 means the trash (only asked here,
        // never sent: a test shouldn't fill the trash); Shift+F8 doesn't.
        app.use_trash = true;
        app.run_action(Action::Delete).unwrap();
        assert_ne!(the_change_confirm(&app).delete_kind, DialogKind::Delete);
        app.cancel_dialog();
        app.run_action(Action::DeletePermanently).unwrap();
        assert_eq!(the_change_confirm(&app).delete_kind, DialogKind::Delete);
        app.cancel_dialog();
        assert!(base.join("junk.txt").exists());

        app.use_trash = false;
        app.run_action(Action::Delete).unwrap();
        let confirm = the_change_confirm(&app);
        assert_eq!(confirm.action, RowAction::DeleteUntracked);
        assert_eq!(confirm.delete_kind, DialogKind::Delete);
        assert!(app.dialog_cancel_focused);
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert!(!base.join("junk.txt").exists());
        assert!(rows_now(&mut app, &base).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_failing_git_says_so_and_a_conflict_is_not_discarded() {
        use crate::git_diff::Group;
        let Some((mut app, base)) = real_repo("pc_test_git_fails", &[("a.txt", "one\n")]) else {
            return;
        };
        std::fs::write(base.join("a.txt"), "changed\n").unwrap();
        rows_now(&mut app, &base);
        select_change(&mut app, Group::Changes, "a.txt");
        // Another git holding the index: this one can't stage.
        std::fs::write(base.join(".git/index.lock"), "").unwrap();
        app.run_action(Action::Rename).unwrap();
        let error = app.error_dialog.take().expect("an error box");
        assert!(error.starts_with("Stage a.txt failed: "), "{error}");
        std::fs::remove_file(base.join(".git/index.lock")).unwrap();
        assert_eq!(rows_now(&mut app, &base), ["Changes M a.txt"]);

        // A conflict row: a note, nothing asked or done.
        let changes = app.left.changes.as_mut().unwrap();
        changes.rows[0].letter = 'U';
        app.run_action(Action::Delete).unwrap();
        assert!(matches!(app.dialog, Dialog::None));
        assert!(app.error_dialog.take().unwrap().contains("conflict"));
        assert_eq!(read(&base, "a.txt"), "changed\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn f2_on_a_conflict_with_markers_left_asks_before_staging() {
        use crate::git_diff::{Group, RowAction};
        let Some((mut app, base)) = real_repo("pc_test_git_conflict_stage", &[("a.txt", "one\n")])
        else {
            return;
        };
        std::fs::write(
            base.join("a.txt"),
            "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> other\n",
        )
        .unwrap();
        assert_eq!(rows_now(&mut app, &base), ["Changes M a.txt"]);
        // Made a conflict row: a real one needs a merge.
        app.left.changes.as_mut().unwrap().rows[0].letter = 'U';
        select_change(&mut app, Group::Changes, "a.txt");
        app.run_action(Action::Rename).unwrap();
        let confirm = the_change_confirm(&app);
        assert_eq!(confirm.action, RowAction::Stage);
        assert!(app.dialog_cancel_focused, "Cancel is the default");
        app.cancel_dialog();
        assert!(matches!(app.dialog, Dialog::None));
        assert_eq!(rows_now(&mut app, &base), ["Changes M a.txt"]);

        // Confirmed: staged.
        app.left.changes.as_mut().unwrap().rows[0].letter = 'U';
        app.run_action(Action::Rename).unwrap();
        app.confirm_dialog().unwrap();
        assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
        assert_eq!(rows_now(&mut app, &base), ["Staged M a.txt"]);

        // Markers gone: staged at once.
        app.run_action(Action::Rename).unwrap();
        std::fs::write(base.join("a.txt"), "resolved\n").unwrap();
        assert_eq!(rows_now(&mut app, &base), ["Changes M a.txt"]);
        app.left.changes.as_mut().unwrap().rows[0].letter = 'U';
        select_change(&mut app, Group::Changes, "a.txt");
        app.run_action(Action::Rename).unwrap();
        assert!(matches!(app.dialog, Dialog::None), "never asks");
        assert_eq!(rows_now(&mut app, &base), ["Staged M a.txt"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_file_menu_says_what_f2_and_f8_do_in_the_changes_view() {
        use crate::git_diff::Group;
        let Some((mut app, base)) = real_repo("pc_test_git_menu_labels", &[("a.txt", "one\n")])
        else {
            return;
        };
        assert_eq!(app.menu_label(Action::Rename), "Rename");
        std::fs::write(base.join("a.txt"), "changed\n").unwrap();
        std::fs::write(base.join("new.txt"), "new\n").unwrap();
        rows_now(&mut app, &base);
        select_change(&mut app, Group::Changes, "a.txt");
        assert_eq!(app.menu_label(Action::Rename), "Stage");
        assert_eq!(app.menu_label(Action::Delete), "Discard");
        assert_eq!(app.menu_label(Action::DeletePermanently), "Discard");
        // Shift+F8 would do just what F8 does here: greyed out.
        assert!(!app.action_enabled(Action::DeletePermanently));
        assert_eq!(app.menu_label(Action::View), "Diff");
        assert_eq!(app.menu_label(Action::Copy), "Copy");
        select_change(&mut app, Group::Untracked, "new.txt");
        assert_eq!(app.menu_label(Action::Delete), "Delete");
        assert_eq!(
            app.menu_label(Action::DeletePermanently),
            "Delete Permanently"
        );
        assert!(app.action_enabled(Action::DeletePermanently));
        app.run_action(Action::Rename).unwrap();
        rows_now(&mut app, &base);
        select_change(&mut app, Group::Staged, "new.txt");
        assert_eq!(app.menu_label(Action::Rename), "Unstage");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The F-key tile with the quick view's keyboard for `key` ("F3").
    fn preview_tile(app: &App, key: &str) -> Option<(&'static str, bool)> {
        let fn_key = menu::FN_KEYS.iter().find(|k| k.key == key).unwrap();
        app.preview_fn_key(fn_key)
    }

    /// A quick view with its keyboard on a pane 38 cells wide (8 bytes a
    /// row) and 10 rows high.
    fn hex_app(name: &str, files: &[(&str, &[u8])]) -> (App, PathBuf) {
        let (mut app, dir) = app_with_files(name, files);
        app.run_action(Action::View).unwrap();
        app.sync_preview_scroll();
        app.preview_focus = true;
        app.preview_visible_width = 38;
        app.preview_visible_lines = 10;
        (app, dir)
    }

    #[test]
    fn file_open_is_enabled_where_enter_does_something() {
        let (mut app, dir) = app_with_files(
            "open_enabled",
            &[
                ("notes.txt", b"hello\n"),
                ("a.bin", b"\0\x01\x02\0"),
                ("photo.png", b"\x89PNG"),
                ("data.json.xz", b"not really"),
            ],
        );
        // A text file: Enter edits it.
        select(&mut app, "notes.txt");
        assert!(app.action_enabled(Action::Open));
        // A binary file: Enter does nothing; neither does a single
        // compressed file (a note only).
        select(&mut app, "a.bin");
        assert!(!app.action_enabled(Action::Open));
        select(&mut app, "data.json.xz");
        assert!(!app.action_enabled(Action::Open));
        // A picture goes to the desktop's viewer; a directory is entered.
        select(&mut app, "photo.png");
        assert!(app.action_enabled(Action::Open));
        select(&mut app, "sub");
        assert!(app.action_enabled(Action::Open));

        // The answer is remembered for the file as it was: once it's text
        // (another size), Open follows.
        select(&mut app, "a.bin");
        assert!(!app.action_enabled(Action::Open));
        std::fs::write(dir.join("a.bin"), "now text\n").unwrap();
        assert!(app.action_enabled(Action::Open));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_binary_file_shows_as_hex_and_f3_switches_only_text() {
        let binary: Vec<u8> = (0..=255).cycle().take(1000).collect();
        let (mut app, dir) = hex_app("hex_auto", &[("a.bin", &binary), ("b.txt", b"hello\n")]);
        assert!(app.preview_shows_hex(), "binary: hex by itself");
        // Its text would be garbage: F3 "Text" dimmed, and idle.
        assert_eq!(preview_tile(&app, "F3"), Some(("Text", false)));
        assert_eq!(preview_tile(&app, "F4"), None, "F4 edits, as ever");
        assert_eq!(preview_tile(&app, "F5"), Some(("Goto", true)));
        assert_eq!(app.menu_shortcut(Action::HexView), Some("[x]"));
        assert!(!app.action_enabled(Action::HexView), "greyed for a binary");
        assert!(!app.preview_next_mode());

        assert!(!app.press_preview_fn_key(Some(Action::Edit)));
        assert!(app.press_preview_fn_key(Some(Action::View)), "taken, idle");
        assert!(app.preview_shows_hex());
        app.run_action(Action::HexView).unwrap();
        assert!(app.preview_shows_hex());
        assert_eq!(preview_tile(&app, "F3"), Some(("Text", false)));
        assert_eq!(preview_tile(&app, "F5"), Some(("Goto", true)));

        // Another file: as it comes again — a text file as text, and F3
        // shows it as hex too.
        select(&mut app, "b.txt");
        app.sync_preview_scroll();
        assert!(!app.preview_shows_hex());
        assert_eq!(preview_tile(&app, "F3"), Some(("Hex", true)));
        assert_eq!(preview_tile(&app, "F5"), None, "F5 is Copy, dimmed");
        assert!(!app.press_preview_fn_key(Some(Action::Copy)));
        assert!(app.action_enabled(Action::HexView));
        app.run_action(Action::HexView).unwrap();
        assert!(app.preview_shows_hex());
        assert_eq!(app.menu_shortcut(Action::HexView), Some("[x]"));
        assert_eq!(preview_tile(&app, "F3"), Some(("Text", true)));
        let data = preview::hex_source(app.active_pane_ref()).unwrap();
        assert_eq!(&data.bytes(0, 16).unwrap()[..], b"hello\n");
        select(&mut app, "a.bin");
        app.sync_preview_scroll();
        assert!(app.preview_shows_hex(), "back to automatic");

        // Without the keyboard, F3 is View and F5 Copy as ever.
        app.preview_focus = false;
        assert_eq!(preview_tile(&app, "F3"), None);
        assert!(!app.press_preview_fn_key(Some(Action::View)));
        assert!(app.preview_shows_hex());
        // A directory has no hex.
        app.preview_focus = true;
        select(&mut app, "sub");
        app.sync_preview_scroll();
        assert!(!app.preview_can_hex());
        assert_eq!(preview_tile(&app, "F3"), Some(("Hex", false)), "dimmed");
        assert!(app.press_preview_fn_key(Some(Action::View)), "taken, idle");
        assert!(app.quick_view);
        assert!(!app.action_enabled(Action::HexView));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_hex_view_scrolls_by_rows_and_keeps_its_byte_across_widths() {
        // 1000 bytes: 125 rows of 8, 63 of 16.
        let binary: Vec<u8> = (0..1000).map(|i| (i % 7) as u8).collect();
        let (mut app, dir) = hex_app("hex_scroll", &[("a.bin", &binary)]);
        app.scroll_preview_down();
        app.scroll_preview_down();
        assert_eq!(app.preview_hex_top, 16);
        app.scroll_preview_page_down();
        assert_eq!(app.preview_hex_top, 96);
        app.scroll_preview_up();
        assert_eq!(app.preview_hex_top, 88);
        app.scroll_preview_to_bottom();
        assert_eq!(app.preview_hex_top, (125 - 10) * 8);
        app.scroll_preview_down();
        assert_eq!(app.preview_hex_top, (125 - 10) * 8, "no further");
        app.scroll_preview_to_top();
        assert_eq!(app.preview_hex_top, 0);
        app.scroll_preview_page_up();
        assert_eq!(app.preview_hex_top, 0);

        // Wider: the same byte on top, at its row of 16's start.
        for _ in 0..11 {
            app.scroll_preview_down();
        }
        assert_eq!(app.preview_hex_top, 88);
        app.preview_visible_width = 80;
        app.scroll_preview_down();
        assert_eq!(app.preview_hex_top, 80 + 16);

        // Sideways and Wrap Lines do nothing to it.
        app.scroll_preview_sideways(true);
        assert_eq!(app.preview_scroll_x, 0);
        app.run_action(Action::WrapLines).unwrap();
        assert_eq!(app.preview_hex_top, 96);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn goto_takes_hex_decimal_and_percent_and_says_what_is_wrong() {
        let binary = vec![0u8; 0x4000];
        let (mut app, dir) = hex_app("hex_goto", &[("a.bin", &binary)]);
        let goto = |app: &mut App, typed: &str| {
            assert!(app.press_preview_fn_key(Some(Action::Copy)));
            let Dialog::TextInput {
                kind: TextInputKind::Goto,
                field,
                ..
            } = &mut app.dialog
            else {
                panic!("no Goto dialog");
            };
            *field = TextField::new(typed.to_string());
            app.confirm_dialog().unwrap();
            assert!(matches!(app.dialog, Dialog::None));
        };
        goto(&mut app, "0x1A40");
        assert_eq!(app.preview_hex_top, 0x1A40);
        goto(&mut app, "1A44h");
        assert_eq!(app.preview_hex_top, 0x1A40, "from its row's start");
        goto(&mut app, "6720");
        assert_eq!(app.preview_hex_top, 6720);
        goto(&mut app, "50%");
        assert_eq!(app.preview_hex_top, 0x2000);
        // Near the end: as far as puts the last row at the bottom.
        goto(&mut app, "0x3FFF");
        assert_eq!(app.preview_hex_top, 0x4000 - 10 * 8);
        assert!(app.error_dialog.is_none());
        goto(&mut app, "0x4000");
        assert!(app.error_dialog.take().unwrap().contains("past the end"));
        assert_eq!(app.preview_hex_top, 0x4000 - 10 * 8, "stays where it was");
        goto(&mut app, "zzz");
        assert!(app.error_dialog.take().unwrap().contains("not an offset"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Opens Go to line with Ctrl+G's `request_goto_line` and answers it.
    fn goto_line(app: &mut App, typed: &str) {
        assert!(app.request_goto_line(), "no Go to line here");
        let Dialog::TextInput {
            kind: TextInputKind::GotoLine,
            field,
            ..
        } = &mut app.dialog
        else {
            panic!("no Go to line dialog");
        };
        *field = TextField::new(typed.to_string());
        app.confirm_dialog().unwrap();
        assert!(matches!(app.dialog, Dialog::None));
    }

    #[test]
    fn go_to_line_takes_a_line_and_a_column() {
        assert_eq!(parse_goto_line(" 12 "), Ok(Some((12, None))));
        assert_eq!(parse_goto_line("12:5"), Ok(Some((12, Some(5)))));
        assert_eq!(parse_goto_line("0"), Ok(Some((1, None))));
        assert_eq!(parse_goto_line(""), Ok(None));
        assert!(parse_goto_line("x").is_err());
        assert!(parse_goto_line("3:").is_err());
    }

    #[test]
    fn go_to_line_in_the_quick_view_centres_a_line_off_screen() {
        let text: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        let (mut app, dir) = hex_app("goto_line_view", &[("a.txt", text.as_bytes())]);
        assert!(!app.preview_shows_hex());
        assert_eq!(
            app.menu_shortcut(Action::GitChanges),
            None,
            "Ctrl+G is Go to line"
        );
        // On screen (ten rows): the view stays.
        goto_line(&mut app, "5");
        assert_eq!(app.preview_scroll, 0);
        // Off it: in the middle; then on screen again, no move.
        goto_line(&mut app, "20");
        assert_eq!(app.preview_scroll, 14);
        goto_line(&mut app, "23");
        assert_eq!(app.preview_scroll, 14);
        // Near the end: the last line at the bottom; past it, the same.
        goto_line(&mut app, "48");
        assert_eq!(app.preview_scroll, 40);
        goto_line(&mut app, "999");
        assert_eq!(app.preview_scroll, 40);
        // Near the start: the first line at the top.
        goto_line(&mut app, "3");
        assert_eq!(app.preview_scroll, 0);
        goto_line(&mut app, "x");
        assert!(
            app.error_dialog
                .take()
                .unwrap()
                .contains("Not a line number")
        );
        // With the keys on the list, Ctrl+G is the Changes view's again.
        app.preview_focus = false;
        assert!(!app.request_goto_line());
        assert_eq!(app.menu_shortcut(Action::GitChanges), Some("Ctrl+G"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn go_to_line_in_hex_asks_for_an_offset() {
        let (mut app, dir) = hex_app("goto_line_hex", &[("a.bin", &[0u8; 64])]);
        assert!(app.request_goto_line());
        assert!(matches!(
            app.dialog,
            Dialog::TextInput {
                kind: TextInputKind::Goto,
                ..
            }
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn go_to_line_in_the_editor_moves_its_cursor() {
        let text: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let (mut app, dir) = app_with_files("goto_line_editor", &[("a.txt", text.as_bytes())]);
        select(&mut app, "a.txt");
        app.run_action(Action::Edit).unwrap();
        app.editor_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(matches!(
            app.dialog,
            Dialog::TextInput {
                kind: TextInputKind::GotoLine,
                ..
            }
        ));
        app.dialog = Dialog::None;
        goto_line(&mut app, "12:4");
        assert_eq!(
            app.editor.as_ref().unwrap().cursor(),
            crate::editor::Pos::new(11, 3)
        );
        // Past a line's end, its end; past the text's, its last line.
        goto_line(&mut app, "2:99");
        assert_eq!(
            app.editor.as_ref().unwrap().cursor(),
            crate::editor::Pos::new(1, 6)
        );
        goto_line(&mut app, "999");
        assert_eq!(
            app.editor.as_ref().unwrap().cursor(),
            crate::editor::Pos::new(29, 0)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ctrl_d_switches_a_diff_to_readable_for_the_session_only() {
        use crate::git_diff::Group;
        let config = own_settings_dir("readable_diff");
        let (mut app, base) = app_in_repo("pc_test_readable_diff");
        let text: String = (1..=10).map(|n| format!("l{n}\n")).collect();
        std::fs::write(base.join("new.txt"), text).unwrap();
        app.run_action(Action::GitChanges).unwrap();
        app.quick_view = true;
        app.preview_focus = true;
        app.preview_visible_lines = 3;
        app.preview_visible_width = 40;
        // Set to git's own, the readable view being the default.
        app.set_setting_value(SettingItem::ReadableDiffs, false);
        select_change(&mut app, Group::Untracked, "new.txt");
        app.sync_preview_scroll();
        let shown = |app: &App| match settled_preview(app) {
            preview::PreviewContent::Diff(diff) => diff.lines.clone(),
            _ => panic!("not a diff"),
        };
        assert_eq!(
            shown(&app)[..3],
            ["new file: new.txt", "@@ -0,0 +1,10 @@", "+l1"]
        );
        // `+l4` at the top stays at the top.
        app.preview_scroll = 5;
        assert!(app.toggle_diff_view());
        assert_eq!(
            shown(&app)[..3],
            ["\u{2500}\u{2500} line 1 \u{2500}\u{2500}", "l1", "l2"]
        );
        assert_eq!(shown(&app)[app.preview_scroll], "l4");
        // Go to line there: the new file's line, off screen so in the
        // middle of the three rows.
        goto_line(&mut app, "7");
        assert_eq!(shown(&app)[app.preview_scroll + 1], "l7");
        // The setting, and what's saved, are as they were.
        assert!(!app.readable_diffs);
        app.persist_settings();
        let saved = std::fs::read_to_string(config.join("settings")).unwrap();
        assert!(saved.contains("readable_diffs=false"), "{saved}");
        // Esc in Settings puts the switches back, but not the view.
        app.run_action(Action::Settings).unwrap();
        app.settings_cancel();
        assert!(app.left.readable_diff);
        assert!(app.toggle_diff_view());
        assert_eq!(shown(&app)[0], "new file: new.txt");
        // No diff shown: Ctrl+D does nothing.
        app.quick_view = false;
        assert!(!app.toggle_diff_view());
        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// The values of every setting but the preset and its group.
    fn others(app: &App) -> Vec<bool> {
        SettingItem::ALL
            .iter()
            .filter(|item| **item != SettingItem::InfoPreset && !item.in_info_preset_group())
            .map(|item| app.setting_value(*item))
            .collect()
    }

    #[test]
    fn the_info_preset_switches_its_group_and_nothing_else() {
        let config = own_settings_dir("info_preset");
        let mut app = App::new().unwrap();
        app.git_available = true;
        let others_before = others(&app);
        app.run_action(Action::Settings).unwrap();
        // On top, selected first.
        assert_eq!(SettingItem::ALL[0], SettingItem::InfoPreset);
        assert!(matches!(app.dialog, Dialog::Settings { selected: 0, .. }));
        let group = |app: &App| INFO_PRESET_GROUP.map(|(item, _)| app.setting_value(item));

        app.settings_select_right();
        assert_eq!(group(&app), [false, false, false, false, true]);
        assert_eq!(app.info_preset(), Some(false));
        assert!(app.left.readable_diff, "the view follows");
        assert!(app.setting_disabled(SettingItem::ShadedGutter), "greyed");
        app.settings_select_left();
        assert_eq!(group(&app), [true, true, true, true, false]);
        assert_eq!(app.info_preset(), Some(true));
        assert!(!app.left.readable_diff);
        assert!(!app.setting_disabled(SettingItem::ShadedGutter));
        assert_eq!(others(&app), others_before, "nothing else moved");

        // One member changed: neither end; Space from there goes to Full.
        app.set_setting_value(SettingItem::PaneTotals, false);
        assert_eq!(app.info_preset(), None);
        assert!(!app.setting_value(SettingItem::InfoPreset));
        app.settings_toggle_selected();
        assert_eq!(app.info_preset(), Some(true));
        app.settings_toggle_selected();
        assert_eq!(app.info_preset(), Some(false));

        // Saved: the group's own values, never the preset.
        app.settings_save();
        let saved = std::fs::read_to_string(config.join("settings")).unwrap();
        for line in [
            "column_headers=false",
            "pane_totals=false",
            "git_status=false",
            "line_numbers=false",
            "readable_diffs=true",
        ] {
            assert!(saved.lines().any(|l| l == line), "{line}\n{saved}");
        }
        assert!(!saved.contains("info_preset"), "{saved}");
        let again = App::new().unwrap();
        assert!(!again.column_headers && !again.pane_totals && again.readable_diffs);

        // Esc puts the group back as it was when the dialog opened.
        app.run_action(Action::Settings).unwrap();
        app.settings_select_left();
        assert_eq!(app.info_preset(), Some(true));
        app.settings_cancel();
        assert_eq!(group(&app), [false, false, false, false, true]);
        assert!(app.left.readable_diff);
        assert_eq!(others(&app), others_before);
        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn without_git_the_preset_leaves_git_status_alone() {
        let mut app = App::new().unwrap();
        app.git_available = false;
        app.git_status = true;
        app.run_action(Action::Settings).unwrap();
        app.settings_select_right();
        assert!(app.git_status, "can't be switched here");
        assert_eq!(app.info_preset(), Some(false), "counted without it");
        app.settings_cancel();
    }

    #[test]
    fn line_numbers_and_the_diff_view_are_settings_kept() {
        let config = own_settings_dir("line_numbers");
        let mut app = App::new().unwrap();
        // Off, and readable, by default.
        assert!(!app.line_numbers);
        assert!(app.readable_diffs);
        assert!(app.left.readable_diff && app.right.readable_diff);
        app.set_setting_value(SettingItem::LineNumbers, true);
        app.set_setting_value(SettingItem::ReadableDiffs, false);
        assert!(!app.left.readable_diff && !app.right.readable_diff);
        // The thin line by default; shaded only with numbers to shade.
        assert!(!app.shaded_gutter);
        assert!(!app.setting_disabled(SettingItem::ShadedGutter));
        app.set_setting_value(SettingItem::ShadedGutter, true);
        app.persist_settings();
        let saved = std::fs::read_to_string(config.join("settings")).unwrap();
        assert!(saved.contains("line_numbers=true"), "{saved}");
        assert!(saved.contains("shaded_line_numbers=true"), "{saved}");
        assert!(saved.contains("readable_diffs=false"), "{saved}");
        let mut again = App::new().unwrap();
        assert!(again.line_numbers);
        assert!(again.shaded_gutter);
        again.line_numbers = false;
        assert!(again.setting_disabled(SettingItem::ShadedGutter));
        assert!(!again.readable_diffs);
        assert!(!again.left.readable_diff && !again.right.readable_diff);
        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn the_quick_view_numbers_text_only_with_the_setting() {
        let text: String = (1..=120).map(|n| format!("{n}\n")).collect();
        let (mut app, dir) = hex_app(
            "gutter_view",
            &[("a.txt", text.as_bytes()), ("b.bin", &[0u8; 8])],
        );
        assert_eq!(app.preview_line_gutter(40), 0, "off by default");
        app.line_numbers = true;
        assert_eq!(
            app.preview_line_gutter(40),
            5,
            "three digits, a space, a line"
        );
        assert_eq!(app.preview_line_gutter(12), 0, "too narrow to bother");
        select(&mut app, "b.bin");
        assert_eq!(app.preview_line_gutter(40), 0, "hex has its offsets");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_big_compressed_file_shows_its_first_megabyte_as_hex() {
        let inside = vec![0u8; preview::PREVIEW_READ_LIMIT + 5000];
        let xz = crate::archive::tests::xz_of(&inside);
        let (mut app, dir) = hex_app("hex_xz_cut", &[("zeros.bin.xz", &xz)]);
        let data = preview::hex_source(app.active_pane_ref()).unwrap();
        assert!(data.cut);
        assert_eq!(data.len, preview::PREVIEW_READ_LIMIT as u64);
        assert_eq!(data.size, None, "what it all unpacks to isn't known");
        // End stops at the buffer's end.
        app.scroll_preview_to_bottom();
        assert_eq!(app.preview_hex_top, data.len - 10 * 8);
        assert!(app.press_preview_fn_key(Some(Action::Copy)));
        if let Dialog::TextInput { field, .. } = &mut app.dialog {
            *field = TextField::new("0x100000".to_string());
        }
        app.confirm_dialog().unwrap();
        let error = app.error_dialog.take().unwrap();
        assert!(error.contains("first 1 MB"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_in_an_archive_shows_as_hex_once_it_is_read() {
        let dir = fs_ops::test_dir("pc_test_hex_zip");
        std::fs::create_dir(dir.join("left")).unwrap();
        std::fs::create_dir(dir.join("right")).unwrap();
        crate::archive::tests::zip_with(
            &dir.join("left/a.zip"),
            &[("bin.dat", b"\x7FELF\0\0\x01"), ("t.txt", b"text\n")],
        );
        let mut app = app_with_panes(&dir.join("left"), &dir.join("right"));
        enter(&mut app, "a.zip");
        select(&mut app, "bin.dat");
        app.run_action(Action::View).unwrap();
        app.sync_preview_scroll();
        app.preview_focus = true;
        app.preview_visible_width = 38;
        app.preview_visible_lines = 10;
        let _ = settled_preview(&app);
        assert!(app.preview_shows_hex());
        let data = preview::hex_source(&app.left).unwrap();
        assert_eq!((data.len, data.size, data.cut), (7, Some(7), false));
        assert_eq!(&data.bytes(0, 16).unwrap()[..], b"\x7FELF\0\0\x01");
        // Text in it, switched to hex.
        select(&mut app, "t.txt");
        app.sync_preview_scroll();
        let _ = settled_preview(&app);
        assert!(!app.preview_shows_hex());
        app.toggle_preview_hex();
        assert!(app.preview_shows_hex());
        let data = preview::hex_source(&app.left).unwrap();
        assert_eq!(&data.bytes(0, 16).unwrap()[..], b"text\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_compressed_file_shows_the_start_it_unpacks_to_as_hex() {
        let inside: Vec<u8> = b"\0\x01ABC".iter().copied().cycle().take(5000).collect();
        let xz = crate::archive::tests::xz_of(&inside);
        let (mut app, dir) = hex_app("hex_xz", &[("data.bin.xz", &xz)]);
        assert!(app.preview_shows_hex());
        let data = preview::hex_source(app.active_pane_ref()).unwrap();
        assert_eq!(data.len, 5000);
        assert!(!data.cut);
        assert_eq!(&data.bytes(5, 5).unwrap()[..], b"\0\x01ABC");
        app.scroll_preview_to_bottom();
        assert_eq!(app.preview_hex_top, (625 - 10) * 8);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The left pane's Changes view as git has it in `work` now.
    fn changes_now(app: &mut App, work: &Path) {
        let fresh = crate::git::query(work).expect("a repo");
        if app.left.git.view.is_none() {
            app.left
                .git
                .set_view(work, (*fresh.status).clone(), &fresh.prefix);
        }
        if app.left.changes.is_none() {
            app.left.open_changes();
        }
        app.left.share_git(&fresh);
    }

    fn commit_subjects(app: &App) -> Vec<String> {
        let changes = app.left.changes.as_ref().unwrap();
        changes.commits.iter().map(|c| c.subject.clone()).collect()
    }

    #[test]
    fn unpushed_commits_are_entered_listed_diffed_and_left_untouched() {
        use crate::git::test_repo::*;
        use crate::git_diff::DiffKind;
        if !has_git() {
            return;
        }
        let name = "pc_test_changes_unpushed";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        push(&work);
        std::fs::write(work.join("a.txt"), "changed\n").unwrap();
        commit_all(&work, "Change a");
        std::fs::write(work.join("b c ż.txt"), "new\n").unwrap();
        let newest = commit_all(&work, "Add b");
        std::fs::write(work.join("a.txt"), "dirty\n").unwrap();
        let log_before = git(&work, &["log", "--format=%H"]);

        let mut app = app_with_panes(&work, &work);
        changes_now(&mut app, &work);
        assert_eq!(change_rows(&app), ["Changes M a.txt"]);
        assert_eq!(commit_subjects(&app), ["Add b", "Change a"]);

        // On a commit: Enter goes in; F2, F3, F4 and F8 have nothing to do.
        app.left.move_down();
        let changes = app.left.changes.as_ref().unwrap();
        assert_eq!(changes.selected_commit().unwrap().hash, newest);
        assert!(app.action_enabled(Action::Open));
        for action in [
            Action::View,
            Action::Edit,
            Action::Rename,
            Action::Delete,
            Action::DeletePermanently,
        ] {
            assert!(!app.action_enabled(action), "{action:?}");
            app.run_action(action).unwrap();
            assert!(matches!(app.dialog, Dialog::None), "{action:?}");
        }
        assert!(!app.quick_view);

        app.run_action(Action::Open).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while app.left.changes.as_ref().unwrap().is_reading_commit() {
            assert!(std::time::Instant::now() < deadline, "git took too long");
            std::thread::sleep(Duration::from_millis(5));
            app.poll_git();
        }
        let view = app.left.changes.as_ref().unwrap().commit.as_ref().unwrap();
        assert_eq!(view.commit.hash, newest);
        let files: Vec<(char, &str)> = view
            .file_list()
            .iter()
            .map(|f| (f.letter, f.path.as_str()))
            .collect();
        assert_eq!(files, [('A', "b c ż.txt")]);

        // Its file: F3 shows what the commit did to it, F4 edits it as it
        // is in the work tree; F2 and F8 still do nothing.
        app.left.move_down();
        let request = preview::diff_request(&app.left).unwrap();
        assert_eq!(
            (request.kind, request.path.as_str()),
            (DiffKind::Commit, "b c ż.txt")
        );
        assert_eq!(request.commit.as_ref().unwrap().hash, newest);
        assert!(app.action_enabled(Action::View));
        assert!(app.action_enabled(Action::Edit));
        for action in [Action::Rename, Action::Delete, Action::DeletePermanently] {
            assert!(!app.action_enabled(action), "{action:?}");
            app.run_action(action).unwrap();
            assert!(matches!(app.dialog, Dialog::None), "{action:?}");
        }
        app.run_action(Action::View).unwrap();
        assert!(app.quick_view);
        app.run_action(Action::View).unwrap();
        assert!(!app.quick_view);

        // A status coming meanwhile keeps the commit open.
        changes_now(&mut app, &work);
        assert!(app.left.changes.as_ref().unwrap().commit.is_some());

        // `..` goes back to the list, on the commit.
        app.left.move_to_top();
        app.run_action(Action::Open).unwrap();
        let changes = app.left.changes.as_ref().unwrap();
        assert!(changes.commit.is_none());
        assert_eq!(changes.selected_commit().unwrap().hash, newest);
        assert!(app.left.in_changes());

        // Nothing was touched.
        assert_eq!(read(&work, "a.txt"), "dirty\n");
        assert_eq!(git(&work, &["log", "--format=%H"]), log_before);

        // Pushed while a commit is open: back to the list, which has none.
        app.run_action(Action::Open).unwrap();
        assert!(app.left.changes.as_ref().unwrap().commit.is_some());
        push(&work);
        changes_now(&mut app, &work);
        let changes = app.left.changes.as_ref().unwrap();
        assert!(changes.commit.is_none() && changes.commits.is_empty());
        assert_eq!(change_rows(&app), ["Changes M a.txt"]);
        remove(name);
    }

    /// Polls git, as the main loop does, until `done` holds.
    fn poll_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !done(app) {
            assert!(std::time::Instant::now() < deadline, "git took too long");
            std::thread::sleep(Duration::from_millis(5));
            app.poll_git();
        }
    }

    /// A repo at `<temp>/<name>/work` with one commit not pushed (adding
    /// `sub/b.txt`) and `a.txt`, `c.txt` and `d.txt` changed; an app whose
    /// left pane has its Changes view open. The commit's hash too.
    fn app_with_unpushed(name: &str) -> (App, PathBuf, String) {
        use crate::git::test_repo::*;
        let work = with_origin(
            name,
            &[("a.txt", "a\n"), ("c.txt", "c\n"), ("d.txt", "d\n")],
        );
        push(&work);
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::write(work.join("sub/b.txt"), "b\n").unwrap();
        let newest = commit_all(&work, "Add b");
        for file in ["a.txt", "c.txt", "d.txt"] {
            std::fs::write(work.join(file), "dirty\n").unwrap();
        }
        let mut app = app_with_panes(&work, &work);
        changes_now(&mut app, &work);
        assert_eq!(
            change_rows(&app),
            ["Changes M a.txt", "Changes M c.txt", "Changes M d.txt"]
        );
        (app, work, newest)
    }

    /// Into the (only) unpushed commit, and onto its file.
    fn onto_the_commits_file(app: &mut App) {
        app.left.move_to_bottom();
        app.run_action(Action::Open).unwrap();
        poll_until(app, |app| {
            !app.left.changes.as_ref().unwrap().is_reading_commit()
        });
        app.left.move_down();
    }

    #[test]
    fn ctrl_g_after_enter_on_a_file_opens_the_changes_view_where_it_was_left() {
        if !crate::git::test_repo::has_git() {
            return;
        }
        let name = "pc_test_changes_reopen";
        let (mut app, work, newest) = app_with_unpushed(name);
        // Enter on a file and Ctrl+G back: on the same file, though the
        // row above it has gone meanwhile.
        app.left.move_down();
        app.run_action(Action::Open).unwrap();
        assert!(!app.left.in_changes());
        assert_eq!(app.left.selected_entry().unwrap().name, "c.txt");
        std::fs::write(work.join("a.txt"), "a\n").unwrap();
        app.run_action(Action::GitChanges).unwrap();
        assert_eq!(app.left.selected_change().unwrap().path, "c.txt");
        changes_now(&mut app, &work);
        assert_eq!(change_rows(&app), ["Changes M c.txt", "Changes M d.txt"]);
        assert_eq!(app.left.selected_change().unwrap().path, "c.txt");

        // Enter on a commit's file goes to it in `sub`; Ctrl+G is back in
        // the commit, on that file.
        onto_the_commits_file(&mut app);
        app.run_action(Action::Open).unwrap();
        assert!(!app.left.in_changes());
        assert!(fs_ops::is_same_path(app.left.real_dir(), &work.join("sub")));
        assert_eq!(app.left.selected_entry().unwrap().name, "b.txt");
        app.run_action(Action::GitChanges).unwrap();
        let changes = app.left.changes.as_ref().unwrap();
        let (commit, file) = changes.selected_commit_file().unwrap();
        assert_eq!(
            (commit.hash.as_str(), file.path.as_str()),
            (newest.as_str(), "sub/b.txt")
        );

        // Brought back once: closed and opened again, it starts afresh.
        app.run_action(Action::GitChanges).unwrap();
        app.run_action(Action::GitChanges).unwrap();
        let changes = app.left.changes.as_ref().unwrap();
        assert!(changes.commit.is_none());
        assert_eq!(changes.selected, 0);

        // Pushed after Enter left the commit: back to the list once git
        // says so.
        onto_the_commits_file(&mut app);
        app.run_action(Action::Open).unwrap();
        crate::git::test_repo::push(&work);
        app.run_action(Action::GitChanges).unwrap();
        assert!(app.left.changes.as_ref().unwrap().commit.is_some());
        poll_until(&mut app, |app| {
            app.left.changes.as_ref().unwrap().commit.is_none()
        });
        assert!(app.left.changes.as_ref().unwrap().commits.is_empty());
        assert_eq!(change_rows(&app), ["Changes M c.txt", "Changes M d.txt"]);
        crate::git::test_repo::remove(name);
    }

    #[test]
    fn ctrl_g_closing_the_changes_view_forgets_it() {
        if !crate::git::test_repo::has_git() {
            return;
        }
        let name = "pc_test_changes_forget";
        let (mut app, _work, _) = app_with_unpushed(name);
        onto_the_commits_file(&mut app);
        app.run_action(Action::GitChanges).unwrap();
        assert!(!app.left.in_changes());
        app.run_action(Action::GitChanges).unwrap();
        let changes = app.left.changes.as_ref().unwrap();
        assert!(changes.commit.is_none());
        assert_eq!(changes.selected, 0);

        // A view Enter left comes back once; Ctrl+G closing that forgets it.
        app.left.move_down();
        app.run_action(Action::Open).unwrap();
        app.run_action(Action::GitChanges).unwrap();
        assert_eq!(app.left.selected_change().unwrap().path, "c.txt");
        app.left.move_down();
        app.run_action(Action::GitChanges).unwrap();
        app.run_action(Action::GitChanges).unwrap();
        assert_eq!(app.left.selected_change().unwrap().path, "a.txt");
        crate::git::test_repo::remove(name);
    }

    #[test]
    fn ctrl_g_in_another_repo_opens_a_fresh_changes_view() {
        use crate::git::test_repo::*;
        if !has_git() {
            return;
        }
        let names = ["pc_test_changes_reopen_one", "pc_test_changes_reopen_two"];
        let [one, two] = names.map(|name| {
            let work = with_origin(name, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
            std::fs::write(work.join("a.txt"), "dirty\n").unwrap();
            std::fs::write(work.join("b.txt"), "dirty\n").unwrap();
            work
        });
        let mut app = app_with_panes(&one, &one);
        changes_now(&mut app, &one);
        app.left.move_down();
        assert_eq!(app.left.selected_change().unwrap().path, "b.txt");
        app.run_action(Action::Open).unwrap();
        assert!(!app.left.in_changes());

        app.left.change_dir(&two).unwrap();
        let fresh = crate::git::query(&two).expect("a repo");
        app.left
            .git
            .set_view(&two, (*fresh.status).clone(), &fresh.prefix);
        app.run_action(Action::GitChanges).unwrap();
        assert_eq!(change_rows(&app), ["Changes M a.txt", "Changes M b.txt"]);
        assert_eq!(app.left.selected_change().unwrap().path, "a.txt");
        names.into_iter().for_each(remove);
    }

    #[test]
    fn without_an_upstream_there_are_no_commits_and_a_clean_repo_has_no_changes() {
        use crate::git::test_repo::*;
        if !has_git() {
            return;
        }
        let name = "pc_test_changes_no_upstream";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        std::fs::write(work.join("a.txt"), "changed\n").unwrap();
        commit_all(&work, "Change a");
        let mut app = app_with_panes(&work, &work);
        changes_now(&mut app, &work);
        let changes = app.left.changes.as_ref().unwrap();
        assert!(changes.rows.is_empty() && changes.commits.is_empty());
        assert!(!changes.is_waiting());
        assert!(!app.action_enabled(Action::Open));
        remove(name);
    }
}
