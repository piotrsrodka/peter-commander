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
use crate::editor::{self, Command as EditorCommand, Editor, Pos};
use crate::fs_ops;
use crate::git_diff;
use crate::git_remote;
use crate::hex::{self, HexData, HexLayout};
use crate::image_preview::ImagePreview;
use crate::job::Job;
use crate::logging;
use crate::menu::{self, Action, MenuCategory, PaneItem};
use crate::pack::PackDialog;
use crate::pane::{Column, Pane, PaneView, SortKey};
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

/// Command > Git Fetch, Pull, Commit or Push under way (one at a time):
/// the look at the branch, its answer waiting for the screen to be free
/// (a fetch's doesn't wait: it runs), then git itself — each off the UI
/// thread (see `App::poll_git_op`).
pub struct GitOp {
    pub op: git_remote::Op,
    stage: GitStage,
}

enum GitStage {
    Looking(Background<git_remote::Next>),
    /// Looked: shown once nothing else is open.
    Ready(git_remote::Next),
    /// Confirmed and running.
    Running(git_remote::Request, Background<git_remote::Outcome>),
}

impl GitOp {
    /// Git itself is running (not just looking at the branch).
    pub fn is_running(&self) -> bool {
        matches!(self.stage, GitStage::Running(..))
    }

    /// For tests: `request` running, until dropped.
    #[cfg(test)]
    pub fn running(request: git_remote::Request) -> GitOp {
        GitOp {
            op: request.op,
            stage: GitStage::Running(
                request,
                Background::spawn(|cancel| {
                    while !cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    anyhow::bail!("cancelled")
                }),
            ),
        }
    }
}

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
/// Rows (or lines) one notch of the mouse wheel scrolls a list, the quick
/// view or the editor by.
pub const WHEEL_LINES: usize = 3;

#[derive(Debug, Clone, Default)]
pub struct PaneHits {
    pub rows: Rect,
    /// In Two Columns, the first column's (left of `column_split`).
    pub targets: Vec<Option<usize>>,
    /// In Two Columns (see `Pane::wants_two_columns`): the separator's
    /// x, and what each row of the second column, right of it, puts the
    /// cursor on. `None` and empty with one column.
    pub column_split: Option<u16>,
    pub second_targets: Vec<Option<usize>>,
    /// Each column header and what a click on it sorts by: Name's is the
    /// type's while the pane is sorted by type.
    pub headers: Vec<(Rect, SortKey)>,
    /// The path in the top border, where a click copies it.
    pub title: Rect,
    /// The first row shown, and the furthest down that can be: where the
    /// wheel scrolls from and how far (see `App::wheel_pane`).
    pub offset: usize,
    pub max_offset: usize,
    /// How far one notch of the wheel scrolls: `WHEEL_LINES` rows, or in
    /// Two Columns a whole column.
    pub wheel_step: usize,
}

impl PaneHits {
    /// What a click at `pos` lands on among the rows (in Two Columns, in
    /// the column it's in; the separator between them is none).
    pub fn row_at(&self, pos: ratatui::layout::Position) -> Option<usize> {
        if !self.rows.contains(pos) {
            return None;
        }
        let targets = match self.column_split {
            Some(split) if pos.x == split => return None,
            Some(split) if pos.x > split => &self.second_targets,
            _ => &self.targets,
        };
        targets
            .get(usize::from(pos.y - self.rows.y))
            .copied()
            .flatten()
    }

    /// Rows a column has, while the pane shows Two Columns.
    pub fn column_rows(&self) -> Option<usize> {
        self.column_split
            .map(|_| usize::from(self.rows.height).max(1))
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
    /// Command > Git Push or Git Pull: what's about to run, asked first.
    ConfirmGit(git_remote::Request),
    /// Command > Git Commit: the message for what's staged.
    GitCommit(GitCommitDialog),
    Settings {
        /// The switch with the cursor, kept while a button has the focus.
        selected: usize,
        /// The focused button, if one has the focus: 0 Save, 1 Cancel.
        /// `None` while a switch has it (no button highlighted then).
        button: Option<usize>,
        /// Values as they were when the dialog opened, so Esc can revert
        /// toggles made during this session instead of just closing.
        original: Vec<bool>,
    },
}

/// Command > Git Commit's dialog: how many files are staged, and the
/// message being typed.
pub struct GitCommitDialog {
    pub prep: git_remote::CommitPrep,
    pub field: TextField,
    /// The focus is on the field rather than the buttons; see
    /// `Transfer::editing`.
    pub editing: bool,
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
    FullPathPrompt,
}

impl SettingItem {
    pub const ALL: &'static [SettingItem] = &[
        // The preset, then its group (`INFO_PRESET_GROUP`, in its order),
        // then the rest in titled groups (see `group_title`). In the
        // preset's group the left side is Full's; elsewhere it's pc's own,
        // built-in or "more", and the right the terminal's, an outside
        // program's or "less".
        SettingItem::InfoPreset,
        SettingItem::ColumnHeaders,
        SettingItem::PaneTotals,
        SettingItem::FullPathPrompt,
        SettingItem::GitStatus,
        SettingItem::LineNumbers,
        SettingItem::ReadableDiffs,
        SettingItem::HideHiddenFiles,
        SettingItem::EditorFocusMode,
        // Appearance
        SettingItem::ClassicStyle,
        // Not offered in a build without the colours (the `syntax`
        // feature); what was saved is kept as it was.
        #[cfg(feature = "syntax")]
        SettingItem::SyntaxHighlight,
        SettingItem::ShadedGutter,
        // Behaviour
        SettingItem::InternalPreview,
        SettingItem::BuiltinEditor,
        SettingItem::MouseCapture,
        SettingItem::UseTrash,
        SettingItem::StartLeftInCwd,
        SettingItem::WaitAfterShellCommand,
    ];

    /// The title of the group this setting opens in the Settings dialog,
    /// drawn as a divider above it.
    pub fn group_title(&self) -> Option<&'static str> {
        match self {
            SettingItem::ClassicStyle => Some("Appearance"),
            SettingItem::InternalPreview => Some("Behaviour"),
            _ => None,
        }
    }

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
            SettingItem::InternalPreview => [("Built-in preview", true), ("External pager", false)],
            SettingItem::BuiltinEditor => [("Built-in editor", true), ("External editor", false)],
            SettingItem::EditorFocusMode => {
                [("Regular editor view", false), ("Focus mode editor", true)]
            }
            SettingItem::MouseCapture => [("App mouse clicks", true), ("Terminal mouse", false)],
            SettingItem::ClassicStyle => [
                ("Classic NC colors", true),
                ("Terminal theme colors", false),
            ],
            SettingItem::StartLeftInCwd => [
                ("Restore last session", false),
                ("Start in launch dir", true),
            ],
            SettingItem::UseTrash => [
                ("F8 moves to trash", true),
                ("F8 deletes permanently", false),
            ],
            SettingItem::ColumnHeaders => [("Show column headers", true), ("No headers", false)],
            SettingItem::PaneTotals => [("Show status bars", true), ("Plain panes", false)],
            SettingItem::GitStatus => [("Show git status", true), ("No git status", false)],
            SettingItem::SyntaxHighlight => [("Syntax highlighting", true), ("Plain text", false)],
            SettingItem::LineNumbers => [("Line numbers", true), ("No line numbers", false)],
            SettingItem::ShadedGutter => {
                [("Numbers on a shade", true), ("Numbers by a line", false)]
            }
            SettingItem::ReadableDiffs => [("Git diff (+/-)", false), ("Readable diff", true)],
            SettingItem::FullPathPrompt => {
                [("Full path prompt", true), ("Folder name prompt", false)]
            }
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
            SettingItem::FullPathPrompt => "full_path_prompt",
        }
    }
}

/// What "Full info / Minimum info" switches, each with its Full value
/// (Minimum is the other one). Nothing else follows it.
pub const INFO_PRESET_GROUP: [(SettingItem, bool); 8] = [
    (SettingItem::ColumnHeaders, true),
    (SettingItem::PaneTotals, true),
    (SettingItem::FullPathPrompt, true),
    (SettingItem::GitStatus, true),
    (SettingItem::LineNumbers, true),
    (SettingItem::ReadableDiffs, false),
    (SettingItem::HideHiddenFiles, false),
    (SettingItem::EditorFocusMode, false),
];

/// Wrap Lines, for the editor and the quick view alike: kept with the
/// settings but not in the Settings dialog, since it's switched from
/// Options > Wrap Lines.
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

/// What a flash says of a copy from `start` to `end` (`text`): the lines
/// it spans (a last one only begun at its start doesn't count), or within
/// one line, its characters.
pub fn copied_note(start: Pos, end: Pos, text: &str) -> String {
    let plural = |count: usize, what: &str| {
        let s = if count == 1 { "" } else { "s" };
        format!("Copied {count} {what}{s}")
    };
    if start.line == end.line {
        return plural(text.chars().count(), "char");
    }
    let lines = end.line - start.line + usize::from(end.col > 0);
    plural(lines, "line")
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
    /// The selection was made with the mouse or Ctrl+A, not by a find:
    /// plain F3 stays Hex/Text then (see `preview_f3_finds_next`).
    pub by_hand: bool,
    /// The previewed text ends with a line break `source` doesn't keep
    /// (never a cut one's): Ctrl+C of a selection to the end adds it.
    ends_with_newline: bool,
}

/// What the quick view is of: a path, and in the Changes view the group its
/// row is in, or the commit it's a file of.
type PreviewKey = (PathBuf, Option<crate::git_diff::Group>, Option<String>);

/// File > Rename Selected with the built-in editor: the list of names open
/// in it, full screen, for `App::finish_bulk_rename` once it closes —
/// saved at least once, the list on disk is what's renamed to; never
/// saved, nothing is.
struct RenameSession {
    list_file: PathBuf,
    dir: PathBuf,
    names: Vec<String>,
    saved: bool,
}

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
    /// Space has applied an item of the dropdown now open (see
    /// `menu_space`): Enter then only closes it, rather than applying the
    /// item under the cursor once more. Cleared as a dropdown opens.
    pub menu_space_applied: bool,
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
    /// What's typed on the command line under the panes, with its cursor.
    pub command_line: TextField,
    /// Where the command line's typed text was last drawn — the cells from
    /// its first shown character to the row's end, and that character's
    /// index — for a click to put the cursor in it. `None` when it wasn't
    /// drawn, or shows nothing to click into.
    pub command_line_hit: Option<(Rect, usize)>,
    /// Where quick search's box was last drawn, on the active pane's
    /// bottom edge (empty with no search), for a click in it to keep the
    /// search going.
    pub quick_search_box: Rect,
    /// While Command > Quick Search is active: what's been typed so far
    /// (shown in a small box on the active pane's bottom edge), the cursor
    /// jumping to the first entry whose name contains it.
    pub quick_search: Option<String>,
    /// The Copy/Move running on a worker thread, if any (only one at a
    /// time).
    pub job: Option<Job>,
    /// Command > Git Push or Git Pull, while one is under way.
    pub git_op: Option<GitOp>,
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
    /// Options > Wrap Lines, for every file the built-in editor opens.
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
    /// Rename Selected's list of names, while the editor has it.
    rename_session: Option<RenameSession>,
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
    /// Whether the command line's prompt is the active pane's whole path
    /// (else just its folder's name: `~` at home, `/` at the root).
    pub full_path_prompt: bool,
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
    /// The last press on the divider that took hold of it: when, and on
    /// which column, for a second one there soon after (a double click)
    /// to put it back in the middle. A drag in between forgets it.
    pub split_last_press: Option<(Instant, u16)>,
    /// After a double click on the divider put it back in the middle,
    /// until the button's let go: the drag and release that follow are
    /// the divider's, and move nothing.
    pub split_reset_held: bool,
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
    /// The flash goes on the menu bar, right of its titles, instead: for
    /// what a click at the top of the screen said (see `flash_on_menu_bar`).
    pub flash_at_top: bool,
    /// The menu bar's free stretch right of its titles (and left of a
    /// background job's readout), as last drawn; empty without the bar.
    pub menu_bar_free: Rect,
    /// Where the path in the quick view's and the editor's titles was
    /// drawn, for a click to copy it (empty while they aren't shown).
    pub preview_title: Rect,
    pub editor_title: Rect,
    /// Where the quick view's text went in the last frame — its cells
    /// only, not the line numbers, the find bar or the status bar — for
    /// the mouse to select in; empty unless it shows a text file.
    pub preview_text_area: Rect,
    /// A press in the quick view's text began a selection a drag goes on
    /// with, till the button's let go.
    pub preview_selecting: bool,
    /// The last press there, and where, for a double click on a word.
    pub preview_last_click: Option<(Instant, ratatui::layout::Position)>,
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
        let full_path_prompt = saved_settings
            .get(SettingItem::FullPathPrompt.key())
            .copied()
            .unwrap_or(false);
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
            menu_space_applied: false,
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
            command_line: TextField::new(String::new()),
            command_line_hit: None,
            quick_search_box: Rect::default(),
            quick_search: None,
            job: None,
            git_op: None,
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
            rename_session: None,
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
            full_path_prompt,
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
            split_last_press: None,
            split_reset_held: false,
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
            flash_at_top: false,
            menu_bar_free: Rect::default(),
            preview_title: Rect::default(),
            preview_text_area: Rect::default(),
            preview_selecting: false,
            preview_last_click: None,
            editor_title: Rect::default(),
            editor_only,
            damaged_file: None,
        };
        app.set_readable_diff(readable_diffs);
        if !editor_only {
            app.restore_sorts();
            app.restore_views();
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

    /// The menu text for `action`: the sort item of a Left/Right menu
    /// matching that pane's sort gets its direction arrow appended, and in the
    /// Changes view Rename and Delete say what F2 and F8 do to the row, as
    /// the F-key bar does.
    pub fn menu_label(&self, action: Action) -> String {
        if let Some(label) = self.changes_fn_key_label(action) {
            return label.to_string();
        }
        let Action::Pane(side, PaneItem::Sort(key)) = action else {
            return action.label().to_string();
        };
        let pane = self.pane_ref(side);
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
        self.flash_at_top = false;
    }

    /// `flash` on the menu bar, right of its last title, where the eye is
    /// after a click on a path in a title (the bottom row when the bar isn't
    /// shown or has no room).
    pub fn flash_on_menu_bar(&mut self, message: String) {
        self.flash(message);
        self.flash_at_top = true;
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

    /// The wheel over `side`'s list (or Changes view): scrolls it
    /// `WHEEL_LINES` rows, held to its ends, leaving the cursor, the active
    /// pane and the keyboard where they are — the cursor may go out of
    /// sight until the next key brings it back (see `Pane::wheel_top`).
    pub fn wheel_pane(&mut self, side: Side, down: bool) {
        let hits = self.pane_hits(side);
        if hits.rows.height == 0 {
            return;
        }
        let (offset, max_offset) = (hits.offset, hits.max_offset);
        let step = hits.wheel_step.max(1);
        let pane = self.pane_mut(side);
        let top = pane.wheel_top.unwrap_or(offset).min(max_offset);
        pane.wheel_top = Some(if down {
            (top + step).min(max_offset)
        } else {
            top.saturating_sub(step)
        });
    }

    /// A key or a click: both lists follow their cursors again, from where
    /// the wheel left them.
    pub fn end_wheel_scroll(&mut self) {
        self.left.wheel_top = None;
        self.right.wheel_top = None;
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
                    | Action::Pane(..)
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
            // Works on the marks, one or more; with none it's plain F2.
            Action::RenameSelected => !self.active_pane_ref().marked.is_empty(),
            Action::ShowProgress => self.job.is_some(),
            Action::GitFetch | Action::GitPull | Action::GitCommit | Action::GitPush => {
                self.git_op.is_none() && self.active_pane_in_repo()
            }
            // Greyed outside a repo like Push and Pull; open, it's there to
            // close the view. Ctrl+G still says why outside one.
            Action::GitChanges => self.active_pane_ref().in_changes() || self.active_pane_in_repo(),
            Action::HexView => self.preview_hex_switchable(),
            // Only where there's something it wraps: the quick view or the
            // editor (the setting is kept for them either way).
            Action::WrapLines => self.quick_view || self.editor.is_some(),
            // `pce` has no panes.
            Action::EqualPanes => !self.editor_only && self.split != EQUAL_SPLIT,
            Action::SwapPanels => self.can_swap_panels(),
            // An archive is always listed flat.
            Action::Pane(side, PaneItem::Tree) => !self.pane_ref(side).in_archive(),
            // Only Brief has columns of names; the tree keeps one.
            Action::Pane(side, PaneItem::TwoColumns) => {
                let pane = self.pane_ref(side);
                pane.view.brief && !pane.tree_active()
            }
            Action::Pane(..) => true,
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
            | Action::Help
            | Action::Settings
            | Action::About
            | Action::ShowTerminal
            | Action::ShowLogs
            | Action::OpenEditor
            | Action::Quit => true,
        }
    }

    /// Whether there are two sides to swap: not in `pce`, nor with the
    /// editor on the whole screen.
    pub fn can_swap_panels(&self) -> bool {
        !self.editor_only
            && !self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.full_screen)
    }

    /// Ctrl+U, as in Norton Commander: the left and right sides change
    /// places with all they show — each pane with its directory, cursor,
    /// marks, view, sort, Git Changes or archive, and the quick view or
    /// the editor beside the active one — and the divider mirrors. The
    /// keyboard stays with the same pane, now on the other side. What's
    /// kept per side for the next start goes along.
    pub fn swap_panels(&mut self) {
        if !self.can_swap_panels() {
            return;
        }
        std::mem::swap(&mut self.left, &mut self.right);
        std::mem::swap(&mut self.left_list_state, &mut self.right_list_state);
        self.toggle_active();
        let flip = |side: &mut Side| {
            *side = match side {
                Side::Left => Side::Right,
                Side::Right => Side::Left,
            }
        };
        if let Some(job) = &mut self.job
            && let Some((_, side)) = &mut job.reveal
        {
            flip(side);
        }
        if let Some(load) = &mut self.archive_load {
            flip(&mut load.side);
        }
        self.last_click = None;
        self.split_drag = None;
        self.split_last_press = None;
        let mirrored = if self.split == EQUAL_SPLIT {
            EQUAL_SPLIT
        } else {
            1000 - self.split
        };
        self.set_split(mirrored);
        state::save_views(self.left.view, self.right.view);
        self.save_state();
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

    /// Options > Wrap Lines, while the quick view shows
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
    /// shows: for a file (on disk, in an archive, a compressed one, a
    /// change's in the Changes view), not a listing or a diff.
    pub fn preview_can_hex(&self) -> bool {
        if !self.quick_view || self.editor.is_some() {
            return false;
        }
        let pane = self.active_pane_ref();
        if preview::diff_request(pane).is_some() {
            return false;
        }
        if pane.in_changes() {
            return preview::changed_file(pane).is_some();
        }
        pane.selected_entry().is_some_and(|entry| !entry.is_dir)
    }

    /// Whether F3 goes round Diff, Text and Hex in the quick view: for a
    /// changed text file that's there in the work tree (see
    /// `preview::cycles_diff`), in the listing or the Changes view.
    pub fn preview_cycles_diff(&self) -> bool {
        self.quick_view && self.editor.is_none() && preview::cycles_diff(self.active_pane_ref())
    }

    /// Whether the quick view shows a changed file's diff.
    fn preview_shows_diff(&self) -> bool {
        self.quick_view
            && self.editor.is_none()
            && preview::diff_request(self.active_pane_ref()).is_some()
    }

    /// The quick view shows a changed file itself (`true`) or its diff:
    /// both panes alike, as the preview may be of either.
    fn set_show_file(&mut self, show: bool) {
        self.left.show_file = show;
        self.right.show_file = show;
    }

    /// Back to how the next file shows first: from its top, as it comes
    /// (a changed file as its diff).
    fn reset_preview_view(&mut self) {
        self.preview_hex = None;
        self.preview_hex_top = 0;
        self.set_show_file(false);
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
    /// binary, whose text would be garbage — or a changed text file, whose
    /// diff F3 goes on from.
    pub fn preview_hex_switchable(&self) -> bool {
        self.preview_cycles_diff() || (self.preview_can_hex() && !self.preview_is_binary())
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

    /// Options > Hex View: hex for this file, or back to how it usually
    /// shows (a changed text file: its diff) — from its top, either way.
    pub fn toggle_preview_hex(&mut self) {
        if !self.preview_hex_switchable() {
            return;
        }
        let hex = !self.preview_shows_hex();
        if self.preview_cycles_diff() {
            self.set_show_file(hex);
            self.preview_hex = hex.then_some(true);
        } else {
            self.preview_hex = Some(hex);
        }
        self.preview_view_from_top();
    }

    /// F3 with the quick view's keyboard: the file's next view — Text and
    /// Hex for a file, and for a changed text file Diff, Text, Hex and back
    /// to Diff — from its top.
    pub fn cycle_preview_view(&mut self) {
        if !self.preview_cycles_diff() {
            return self.toggle_preview_hex();
        }
        if self.preview_shows_diff() {
            self.set_show_file(true);
            self.preview_hex = Some(false);
        } else if !self.preview_shows_hex() {
            self.preview_hex = Some(true);
        } else {
            self.set_show_file(false);
            self.preview_hex = None;
        }
        self.preview_view_from_top();
    }

    /// The quick view's new view, from its top, with no search in it.
    fn preview_view_from_top(&mut self) {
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
    /// ("another view"; dimmed for a listing or a diff of a file that's
    /// gone, which have no hex, and as "Text" for a binary file, which has
    /// no text) — for a changed text file, round its diff, text and hex,
    /// naming the next,
    /// F5 in hex goes to an offset. F3 is Find Next instead while a search
    /// is going on (see `preview_f3_finds_next`); F4 edits, as in the panel.
    pub fn preview_fn_key(&self, key: &menu::FnKey) -> Option<(&'static str, bool)> {
        if !self.quick_view || !self.preview_focus || self.editor.is_some() {
            return None;
        }
        match key.action {
            Some(Action::View) if self.preview_f3_finds_next() => None,
            Some(Action::View) if self.preview_cycles_diff() => Some((
                if self.preview_shows_diff() {
                    "Text"
                } else if self.preview_shows_hex() {
                    "Diff"
                } else {
                    "Hex"
                },
                true,
            )),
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
            Some(Action::View) => self.cycle_preview_view(),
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
                    .is_some_and(|find| !find.by_hand && find.text.selection().is_some()))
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
        let Some(target) = preview::text_target(pane) else {
            return false;
        };
        if self
            .preview_find
            .as_ref()
            .is_some_and(|find| find.target == target)
        {
            return true;
        }
        let size = match pane.selected_entry() {
            Some(entry) => entry.size,
            // A change's file in the Changes view.
            None => std::fs::metadata(&target).map_or(0, |meta| meta.len()),
        };
        let truncated = size > preview::PREVIEW_READ_LIMIT as u64;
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
            by_hand: false,
            ends_with_newline: lines.ends_with_newline && !truncated,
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

    /// Where in the quick view's text the cell at `pos` is, held to the
    /// text's cells (a drag past them selects up to their edge): through
    /// the scroll, sideways too, and the wrapped rows, as drawn.
    pub fn preview_pos_at(&self, pos: ratatui::layout::Position) -> Option<Pos> {
        let area = self.preview_text_area;
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let x = usize::from(pos.x.clamp(area.x, area.right() - 1) - area.x);
        let y = usize::from(pos.y.clamp(area.y, area.bottom() - 1) - area.y);
        let content = preview::build_preview(self.active_pane_ref());
        let preview::PreviewContent::Text(lines) = &content else {
            return None;
        };
        let lines: &[String] = lines;
        let row = self.preview_scroll + y;
        let wrap = self
            .wrap_lines
            .then(|| crate::editor::wrap_width_for(usize::from(area.width)));
        let (line, sub, x) = match wrap {
            None => (row, 0, x + self.preview_scroll_x),
            Some(_) => {
                let mut seen = 0;
                let mut found = (lines.len(), 0);
                for (idx, line) in lines.iter().enumerate() {
                    let count = crate::editor::LineLayout::new(line, wrap).starts.len();
                    if seen + count > row {
                        found = (idx, row - seen);
                        break;
                    }
                    seen += count;
                }
                (found.0, found.1, x)
            }
        };
        // Below the last line: the end of the text.
        let Some(text) = lines.get(line) else {
            let last = lines.len().saturating_sub(1);
            let len = lines.get(last).map_or(0, |line| line.chars().count());
            return Some(Pos::new(last, len));
        };
        let layout = crate::editor::LineLayout::new(text, wrap);
        Some(Pos::new(line, layout.col_at(sub, x)))
    }

    /// A press of the left button on the quick view's text: a selection
    /// starts there (the one there was goes) — or with `extend` (Shift)
    /// it stretches to there; with `word` (a double click), the word
    /// there is selected. Returns whether it was on text to select in.
    pub fn preview_press(
        &mut self,
        pos: ratatui::layout::Position,
        extend: bool,
        word: bool,
    ) -> bool {
        let Some(at) = self.preview_pos_at(pos) else {
            return false;
        };
        if !self.ensure_preview_find() {
            return false;
        }
        let Some(find) = &mut self.preview_find else {
            return false;
        };
        // As in the editor: with the find bar open the mouse selects
        // nothing (the match is the selection there).
        if find.text.find.is_some() {
            return true;
        }
        if word {
            let (start, end) = find.text.word_at(at);
            find.text.select_between(start, end);
        } else {
            find.text.select_to(at, extend);
        }
        find.by_hand = true;
        self.preview_selecting = !word;
        true
    }

    /// A drag after a press on the quick view's text: the selection
    /// stretches to the cell under the pointer.
    pub fn preview_drag(&mut self, pos: ratatui::layout::Position) {
        if !self.preview_selecting {
            return;
        }
        let Some(at) = self.preview_pos_at(pos) else {
            return;
        };
        if let Some(find) = &mut self.preview_find
            && find.text.find.is_none()
        {
            find.text.select_to(at, true);
            find.by_hand = true;
        }
    }

    /// Ctrl+A with the quick view's keyboard: all its text selected (what
    /// it loaded of a big file). Returns whether it shows text.
    pub fn preview_select_all(&mut self) -> bool {
        if !self.ensure_preview_find() {
            return false;
        }
        if let Some(find) = &mut self.preview_find
            && find.text.find.is_none()
        {
            find.text.apply(EditorCommand::SelectAll);
            find.by_hand = true;
        }
        true
    }

    /// Ctrl+C with the quick view's keyboard: what's selected in its text
    /// to the clipboard, as the editor's Ctrl+C, and a flash saying how
    /// much; with nothing selected, a flash saying so.
    pub fn copy_preview_selection(&mut self) {
        let pane = self.active_pane_ref();
        let text_shown = !self.preview_shows_hex()
            && matches!(
                preview::build_preview(pane),
                preview::PreviewContent::Text(_)
            );
        if !text_shown {
            return;
        }
        let selected = self
            .preview_find
            .as_ref()
            .filter(|find| {
                preview::text_target(self.active_pane_ref()).as_ref() == Some(&find.target)
            })
            .and_then(|find| {
                let (start, end) = find.text.selection()?;
                let mut text = find.text.selected_text()?;
                // To the very end of a text ending in a line break: that
                // too, as the editor (where it's one more, empty, line)
                // copies it.
                let lines = find.text.lines();
                let last = lines.len().saturating_sub(1);
                if find.ends_with_newline
                    && end.line == last
                    && lines
                        .get(last)
                        .is_some_and(|line| end.col == line.chars().count())
                {
                    text.push('\n');
                    return Some((start, Pos::new(last + 1, 0), text));
                }
                Some((start, end, text))
            });
        match selected {
            Some((start, end, text)) => self.copy_text(start, end, text),
            None => self.flash("Nothing selected".to_string()),
        }
    }

    /// Selected text from `start` to `end` to the clipboard, and a flash
    /// saying how much: the editor's Ctrl+C and the quick view's.
    fn copy_text(&mut self, start: Pos, end: Pos, text: String) {
        self.flash(copied_note(start, end, &text));
        self.clipboard.copy(text);
    }

    /// Runs a find step, then remembers the search and brings the match it
    /// landed on into view.
    fn run_preview_find(&mut self, step: impl FnOnce(&mut Editor)) {
        let Some(find) = &mut self.preview_find else {
            return;
        };
        step(&mut find.text);
        find.by_hand = false;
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
        // Asked only for a quick view: whether a changed file's diff shows
        // reads the file.
        let diff = self
            .quick_view
            .then(|| preview::diff_request(pane))
            .flatten();
        preview::cancel_diff_unless(diff.as_ref());
        if !self.quick_view || diff.is_none() {
            preview::forget_diff_colours();
        }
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
            self.reset_preview_view();
            self.preview_find = None;
            self.last_preview_target = target;
        }
    }

    pub fn quit(&mut self) {
        self.drop_rename_session();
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
    /// files of a commit entered in its Changes view, or a page of its
    /// History, are being read.
    pub fn git_pending(&self) -> bool {
        self.git_op.is_some()
            || [&self.left, &self.right].into_iter().any(|pane| {
                pane.git.is_pending()
                    || pane.changes.as_ref().is_some_and(|changes| {
                        changes.is_reading_commit() || changes.history.is_reading()
                    })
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

    /// Whether the active pane's directory is in a git work tree, for Git
    /// Push and Pull: its status says so — or, with the git status setting
    /// off (no status kept outside the Changes view), a `.git` here or
    /// above is taken as a yes, and the look at the branch tells.
    fn active_pane_in_repo(&self) -> bool {
        let pane = self.active_pane_ref();
        if pane.in_archive() {
            return false;
        }
        if pane.repo_root().is_some() {
            return true;
        }
        !self.show_git() && !pane.in_changes() && crate::git::has_dot_git(pane.real_dir())
    }

    /// Command > Git Fetch, Pull, Commit or Push: a look at the active
    /// pane's branch, in the background; the dialog (or a note) once it's
    /// there, or for a fetch git itself straight away. Never started but
    /// by the user: no fetch of pc's own.
    fn start_git_op(&mut self, op: git_remote::Op) {
        self.end_quick_search();
        if self.git_op.is_some() {
            return;
        }
        let dir = self.active_pane_ref().real_dir().to_path_buf();
        self.git_op = Some(GitOp {
            op,
            stage: GitStage::Looking(Background::spawn(move |_| {
                Ok(git_remote::prepare(op, &dir))
            })),
        });
    }

    /// The confirmed push, pull or commit (or a fetch), run in the
    /// background.
    fn run_git_op(&mut self, request: git_remote::Request) {
        let op = request.op;
        let work = request.clone();
        self.git_op = Some(GitOp {
            op,
            stage: GitStage::Running(
                request,
                Background::spawn(move |_| Ok(git_remote::run(&work)?)),
            ),
        });
    }

    /// Called every loop iteration: Git Push or Pull moved along — its
    /// dialog (or note) shown once the look at the branch is back and
    /// nothing else is open; once git is done, how it went (a flash, or the
    /// error box with git's message and all its output in the log), the
    /// panes and their git status read again.
    pub fn poll_git_op(&mut self) {
        let Some(git_op) = &mut self.git_op else {
            return;
        };
        match &git_op.stage {
            GitStage::Looking(looking) => {
                let Some(next) = looking.try_take() else {
                    return;
                };
                let next = next.unwrap_or_else(|err| {
                    git_remote::Next::Notice(format!("{}: {err:#}", git_op.op.title()))
                });
                // A fetch asks nothing: it runs whatever is open.
                if let git_remote::Next::Run(request) = next {
                    self.run_git_op(request);
                    return;
                }
                git_op.stage = GitStage::Ready(next);
                self.poll_git_op();
            }
            GitStage::Ready(_) => {
                if self.something_open()
                    || self.help_open
                    || self.logs_open
                    || self.about_open
                    || self.job_visible
                {
                    return;
                }
                let Some(GitOp {
                    stage: GitStage::Ready(next),
                    ..
                }) = self.git_op.take()
                else {
                    return;
                };
                match next {
                    git_remote::Next::Ask(request) => {
                        self.dialog = Dialog::ConfirmGit(request);
                        self.dialog_cancel_focused = false;
                    }
                    git_remote::Next::Commit(prep) => {
                        self.dialog = Dialog::GitCommit(GitCommitDialog {
                            prep,
                            field: TextField::new(String::new()),
                            editing: true,
                        });
                        self.dialog_cancel_focused = false;
                    }
                    git_remote::Next::Run(request) => self.run_git_op(request),
                    git_remote::Next::Flash(message) => self.flash(message),
                    git_remote::Next::Notice(message) => self.set_notice(message),
                }
            }
            GitStage::Running(request, running) => {
                let Some(outcome) = running.try_take() else {
                    return;
                };
                let request = request.clone();
                self.git_op = None;
                match outcome {
                    Ok(outcome) => {
                        let lines = git_remote::log_lines(&request, &outcome);
                        match git_remote::result(&request, &outcome) {
                            Ok(message) => {
                                for line in &lines {
                                    logging::log_info(line);
                                }
                                self.flash(message);
                            }
                            Err(message) => {
                                for line in &lines {
                                    logging::log_error(line);
                                }
                                self.set_error(message);
                            }
                        }
                    }
                    Err(err) => {
                        self.set_error(format!("{}: cannot run git: {err:#}", request.op.title()))
                    }
                }
                // Not `?`, as for a job: a pane that can't be listed any
                // more mustn't end the program.
                if let Err(err) = self.left.reload() {
                    self.set_error(format!("Cannot reload left pane: {err}"));
                }
                if let Err(err) = self.right.reload() {
                    self.set_error(format!("Cannot reload right pane: {err}"));
                }
                self.refresh_git();
                self.check_edited_file(true);
            }
        }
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
        if let Some((target, side)) = reveal {
            self.pane_mut(side).select_path(&target);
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
            || preview::diff_colours_pending()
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

    /// An item of `side`'s Left/Right menu, for that pane whichever one
    /// is active: its view, kept for the next start, its sort, or Re-read.
    fn run_pane_item(&mut self, side: Side, item: PaneItem) {
        let pane = self.pane_mut(side);
        let mut view = pane.view;
        match item {
            PaneItem::Full => view.set_full(),
            PaneItem::Brief => view.set_brief(),
            PaneItem::TwoColumns => view.two_columns = !view.two_columns,
            PaneItem::Size => view.toggle(Column::Size),
            PaneItem::Date => view.toggle(Column::Date),
            PaneItem::Time => view.toggle(Column::Time),
            PaneItem::Tree => {
                let result = pane.set_tree(!view.tree);
                if let Err(err) = result {
                    self.set_error(format!("Cannot reload pane: {err}"));
                }
                if !self.editor_only {
                    state::save_views(self.left.view, self.right.view);
                }
                return;
            }
            PaneItem::Sort(key) => {
                if let Err(err) = pane.set_sort(key) {
                    self.set_error(format!("Cannot reload pane: {err}"));
                }
                return;
            }
            PaneItem::Reread => {
                pane.git.mark_dirty();
                if let Err(err) = pane.reload_keeping_selection() {
                    self.set_error(format!("Cannot reload pane: {err}"));
                }
                return;
            }
        }
        pane.view = view;
        if !self.editor_only {
            state::save_views(self.left.view, self.right.view);
        }
    }

    /// Each pane's view (Left/Right menus) from last session.
    fn restore_views(&mut self) {
        let Some((left, right)) = state::load_views() else {
            return;
        };
        for (side, view) in [(Side::Left, left), (Side::Right, right)] {
            let pane = self.pane_mut(side);
            pane.view = PaneView {
                tree: false,
                ..view
            };
            // The tree is listed anew.
            if view.tree
                && let Err(err) = pane.set_tree(true)
            {
                self.set_error(format!("Cannot reload pane: {err}"));
            }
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

    /// File > Rename Selected: the marked items (one or more) go one name
    /// per line into a temp file, which the built-in editor opens (see
    /// `edit_rename_list`) — or with the External editor setting, `main`
    /// in $EDITOR.
    fn request_bulk_rename(&mut self) {
        let pane = self.active_pane_ref();
        let items = pane.marked_items();
        if items.is_empty() {
            return;
        }
        // Each name is renamed where it is: in the tree, they have to be
        // in one directory.
        let Some(dir) = common_parent(&items) else {
            self.set_error(
                "Rename selected works on items in one directory: these are in several".to_string(),
            );
            return;
        };
        let names: Vec<String> = items.into_iter().map(|(name, _)| name).collect();
        if names
            .iter()
            .any(|name| name.contains('\n') || name.contains('\r'))
        {
            self.set_error(
                "Rename selected cannot handle names containing line breaks".to_string(),
            );
            return;
        }
        // One of its own each time: a list from before may still be open.
        static LISTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let nth = LISTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let list_file =
            env::temp_dir().join(format!("pc-bulk-rename-{}-{nth}.txt", std::process::id()));
        if let Err(err) = std::fs::write(&list_file, bulk_rename::list_text(&names)) {
            self.set_error(format!(
                "Rename selected: cannot write {}: {err}",
                list_file.display()
            ));
            return;
        }
        if self.builtin_editor && !self.editor_only {
            self.edit_rename_list(RenameSession {
                list_file,
                dir,
                names,
                saved: false,
            });
            return;
        }
        self.external_request = Some(ExternalRequest::RenameSelected {
            list_file,
            dir,
            names,
        });
    }

    /// Rename Selected with the built-in editor: the list of names in it,
    /// full screen, until Esc — saved (Ctrl+S), the names are renamed as
    /// after $EDITOR; never saved, nothing is. A file being edited with
    /// unsaved changes isn't put aside for it: that's said instead.
    fn edit_rename_list(&mut self, session: RenameSession) {
        if self.editor.as_ref().is_some_and(Editor::is_modified) {
            let _ = std::fs::remove_file(&session.list_file);
            self.set_notice(
                "Rename selected: save or close the file being edited first".to_string(),
            );
            return;
        }
        let mut editor = match Editor::open(&session.list_file) {
            Ok(editor) => editor,
            Err(message) => {
                let _ = std::fs::remove_file(&session.list_file);
                self.set_error(format!("Rename selected: {message}"));
                return;
            }
        };
        let count = session.names.len();
        let items = if count == 1 { "item" } else { "items" };
        editor.title = Some(format!(
            "Rename {count} {items}: one name per line, Ctrl+S then Esc"
        ));
        self.install_editor(editor);
        if let Some(editor) = &mut self.editor {
            editor.full_screen = true;
        }
        self.rename_session = Some(session);
    }

    /// Rename Selected's editor closed: on to the renaming if the list was
    /// saved, else it's all off.
    fn end_rename_session(&mut self, session: RenameSession) {
        if session.saved {
            self.finish_bulk_rename(&session.list_file, session.dir, &session.names, true);
        } else {
            let _ = std::fs::remove_file(&session.list_file);
            self.flash("Rename selected cancelled: the list was not saved".to_string());
        }
    }

    /// Rename Selected's editor going without renaming anything (quitting,
    /// or another file taking the editor): its list goes too.
    fn drop_rename_session(&mut self) {
        if let Some(session) = self.rename_session.take() {
            let _ = std::fs::remove_file(&session.list_file);
        }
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
        // Rename Selected's list stays where it was put.
        if self.rename_session.is_some()
            && self.editor_has_focus()
            && matches!(action, Action::Rename | Action::SaveAs)
        {
            return Some(
                "Not while renaming selected: save the list (Ctrl+S) and close it (Esc)"
                    .to_string(),
            );
        }
        if matches!(
            action,
            Action::GitChanges
                | Action::GitFetch
                | Action::GitPull
                | Action::GitCommit
                | Action::GitPush
        ) && !self.git_available
        {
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
        // Left/Right work on that pane's file list.
        if let Action::Pane(side, item) = action
            && self.pane_ref(side).in_changes()
        {
            let menu = match side {
                Side::Left => "Left",
                Side::Right => "Right",
            };
            let label = item.label();
            return Some(format!(
                "{menu} > {label} works on the file list: Esc or Ctrl+G goes back to it"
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
        // F2 and F8 off a file's row (a group header, a commit, `..`):
        // nothing there to stage or discard.
        if self.active_pane_ref().in_changes()
            && matches!(
                action,
                Action::Rename | Action::Delete | Action::DeletePermanently
            )
            && self.active_pane_ref().selected_change().is_none()
        {
            return Some("Put the cursor on a changed file first".to_string());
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

    /// The keyboard between the editor in its pane and the file list
    /// beside it: Tab on the list gives it back to the editor (in the
    /// editor, Tab indents; a click on the list hands the keyboard over).
    pub fn toggle_editor_focus(&mut self) {
        self.set_list_focus(!self.list_focus);
    }

    /// The keyboard to the file list beside the editor (`true`) or to the
    /// editor — by a click, or Tab on the list. A quick search on the list
    /// ends with it.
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
    /// like the keys, and so do the Left/Right menus' switches: `[x]` for
    /// a column shown, `(*)` for the view and the sort in use.
    pub fn menu_shortcut(&self, action: Action) -> Option<&'static str> {
        if let Action::Pane(side, item) = action {
            let pane = self.pane_ref(side);
            let view = pane.view;
            let (on, radio) = match item {
                PaneItem::Full => (!view.brief, true),
                PaneItem::Brief => (view.brief, true),
                PaneItem::TwoColumns => (view.two_columns, false),
                PaneItem::Tree => (view.tree, false),
                PaneItem::Size => (view.shows(Column::Size), false),
                PaneItem::Date => (view.shows(Column::Date), false),
                PaneItem::Time => (view.shows(Column::Time), false),
                PaneItem::Sort(key) => (pane.sort_key == key, true),
                PaneItem::Reread => return None,
            };
            return Some(match (radio, on) {
                (true, true) => "(*)",
                (true, false) => "( )",
                (false, true) => "[x]",
                (false, false) => "[ ]",
            });
        }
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
        self.menu_space_applied = false;
        self.menu_scroll = 0;
        self.menu_view.clear();
        self.menu_bar_tiles.clear();
        self.menu_item_tiles.clear();
    }

    /// F9: the menu bar, on File, what F9 is for most often.
    pub fn open_menu(&mut self) {
        self.open_menu_at(self.menu_category_for('f').unwrap_or(0));
    }

    /// Opens the menu directly on `category` — used when clicking a menu
    /// bar label, which should jump straight to that category rather than
    /// always starting from File like `open_menu` does.
    pub fn open_menu_at(&mut self, category: usize) {
        self.menu_open = true;
        self.menu_category = category.min(self.menu_bar().len() - 1);
        self.menu_item = 0;
        self.menu_space_applied = false;
        self.menu_scroll = 0;
        self.menu_view.clear();
        self.snap_menu_item_to_enabled();
    }

    pub fn close_menu(&mut self) {
        self.menu_open = false;
        self.menu_space_applied = false;
    }

    pub fn menu_left(&mut self) {
        if self.menu_category == 0 {
            self.menu_category = self.menu_bar().len() - 1;
        } else {
            self.menu_category -= 1;
        }
        self.menu_item = 0;
        self.menu_space_applied = false;
        self.menu_scroll = 0;
        self.menu_view.clear();
        self.snap_menu_item_to_enabled();
    }

    pub fn menu_right(&mut self) {
        self.menu_category = (self.menu_category + 1) % self.menu_bar().len();
        self.menu_item = 0;
        self.menu_space_applied = false;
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

    /// Space in the pulldown: an item drawn with a switch — `[x]` or `(*)`:
    /// a column, Tree, Full/Brief, a sort, Wrap Lines, Hex View — is
    /// applied with the menu left open, the view changing behind it at
    /// once. Re-read and the other items take Enter.
    pub fn menu_space(&mut self) -> Result<()> {
        let action = self.menu_bar()[self.menu_category].items[self.menu_item];
        let is_switch = matches!(
            self.menu_shortcut(action),
            Some("[x]" | "[ ]" | "(*)" | "( )")
        );
        if is_switch && self.action_enabled(action) {
            self.menu_space_applied = true;
            self.run_action(action)?;
        }
        Ok(())
    }

    /// Enter in the pulldown: the item under the cursor, the menu closing.
    /// Once Space has applied something in this dropdown, though, Enter is
    /// the "done" after it and only closes the menu — applying the item
    /// again would undo a switch just ticked with Space.
    pub fn menu_enter(&mut self) -> Result<()> {
        if self.menu_space_applied {
            self.close_menu();
            return Ok(());
        }
        self.confirm_menu_selection()
    }

    pub fn confirm_menu_selection(&mut self) -> Result<()> {
        let action = self.menu_bar()[self.menu_category].items[self.menu_item];
        self.menu_open = false;
        self.run_action(action)
    }

    pub fn run_action(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Open => self.open_selected()?,
            Action::Rename if self.editor_has_focus() && self.ruled_out(action).is_none() => {
                self.request_rename_edited_file()
            }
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
            Action::SwapPanels => self.swap_panels(),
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
            Action::GitFetch => self.start_git_op(git_remote::Op::Fetch),
            Action::GitPull => self.start_git_op(git_remote::Op::Pull),
            Action::GitCommit => self.start_git_op(git_remote::Op::Commit),
            Action::GitPush => self.start_git_op(git_remote::Op::Push),
            Action::QuickSearch => {
                self.quick_search = Some(String::new());
            }
            Action::Pane(side, item) => self.run_pane_item(side, item),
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
                    button: None,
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
            SettingItem::FullPathPrompt => self.full_path_prompt,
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
            SettingItem::FullPathPrompt => self.full_path_prompt = value,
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

    /// Up/Down go over the switches and the row of buttons, round:
    /// Down past the last switch focuses Save, Down there the first switch;
    /// Up from the buttons goes to the last switch, from the first to Save.
    pub fn settings_move_up(&mut self) {
        if let Dialog::Settings {
            selected, button, ..
        } = &mut self.dialog
        {
            if button.take().is_some() {
                *selected = SettingItem::ALL.len() - 1;
            } else if *selected == 0 {
                *button = Some(0);
            } else {
                *selected -= 1;
            }
        }
    }

    pub fn settings_move_down(&mut self) {
        if let Dialog::Settings {
            selected, button, ..
        } = &mut self.dialog
        {
            if button.take().is_some() {
                *selected = 0;
            } else if *selected + 1 == SettingItem::ALL.len() {
                *button = Some(0);
            } else {
                *selected += 1;
            }
        }
    }

    /// Tab: from a switch to Save, then Cancel, then the first switch;
    /// Shift+Tab back the same way, Save returning to the switch it was
    /// entered from.
    pub fn settings_tab(&mut self, forward: bool) {
        if let Dialog::Settings {
            selected, button, ..
        } = &mut self.dialog
        {
            *button = match (*button, forward) {
                (None, true) => Some(0),
                (Some(0), true) => Some(1),
                (Some(_), true) => {
                    *selected = 0;
                    None
                }
                (None, false) => Some(1),
                (Some(0), false) => None,
                (Some(_), false) => Some(0),
            };
        }
    }

    /// Whether a button (not a switch) has the focus.
    pub fn settings_button_focused(&self) -> bool {
        matches!(
            self.dialog,
            Dialog::Settings {
                button: Some(_),
                ..
            }
        )
    }

    /// Left/Right on the buttons: the other one, as in the other dialogs.
    pub fn settings_other_button(&mut self) {
        if let Dialog::Settings {
            button: Some(button),
            ..
        } = &mut self.dialog
        {
            *button = 1 - *button;
        }
    }

    /// Enter: Cancel with Cancel focused, otherwise Save (from a switch too).
    pub fn settings_enter(&mut self) {
        if matches!(
            self.dialog,
            Dialog::Settings {
                button: Some(1),
                ..
            }
        ) {
            self.settings_cancel();
        } else {
            self.settings_save();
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
        if let Dialog::Settings {
            selected,
            button: None,
            ..
        } = &self.dialog
        {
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
        if let Dialog::Settings {
            selected,
            button: None,
            ..
        } = &self.dialog
        {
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
            // A row deep in the tree runs by its path from the pane's
            // directory, where it runs.
            let command = if cfg!(windows) {
                format!("\"{}\"", entry.name.replace('/', "\\"))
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
        self.flash_on_menu_bar(format!("Copied: {text}"));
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
        let name = entry.leaf().to_string();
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
        for (side, was_on) in [Side::Left, Side::Right].into_iter().zip(was_on) {
            if was_on {
                self.pane_mut(side).select_path(dest);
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
            self.reset_preview_view();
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
        self.drop_rename_session();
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
            vec![(entry.leaf().to_string(), src)]
        } else {
            items
        };
        // Marked at different levels of the tree, two of the same name
        // would land on one another.
        if let Some(name) = same_name_twice(&items) {
            self.set_error(format!(
                "Two marked items are both called \"{name}\": copy or move them separately"
            ));
            return;
        }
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
            // Beside it, as an archive is (in the tree, maybe below the
            // pane's directory).
            let dest_dir = src.parent().map_or_else(
                || self.active_pane_ref().real_dir().to_path_buf(),
                Path::to_path_buf,
            );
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
        let (kind, name) = crate::archive::compressed_of(entry.leaf())?;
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
        // Beside the archive, which in the tree may be below the pane's
        // directory.
        let dest_dir = archive.path.parent().map_or_else(
            || self.active_pane_ref().real_dir().to_path_buf(),
            Path::to_path_buf,
        );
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
            items.push((entry.leaf().to_string(), src));
        }
        if let Some(name) = same_name_twice(&items) {
            self.set_error(format!(
                "Two marked items are both called \"{name}\": pack them separately"
            ));
            return;
        }
        // Beside them: in the tree, the directory they're all in, if
        // there's one, else the pane's.
        let dest_dir = common_parent(&items).unwrap_or_else(|| pane.real_dir().to_path_buf());
        let base = match items.as_slice() {
            [] => return,
            [(name, _)] => name.clone(),
            _ => dest_dir.file_name().map_or_else(
                || "archive".to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
        };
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
        self.reset_preview_view();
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
        if !self.quick_view
            || self.image_preview.is_detected()
            || preview::picture_target(self.active_pane_ref(), true).is_none()
        {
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
        // Ctrl+U, which the editor has no use for, swaps the sides as on
        // the list: the editor goes along with the keyboard and all it
        // holds (not full screen, nor in `pce`: no sides there).
        if code == KeyCode::Char('u')
            && modifiers.contains(KeyModifiers::CONTROL)
            && !modifiers.contains(KeyModifiers::ALT)
        {
            self.swap_panels();
            return Ok(());
        }
        let Some(editor) = &mut self.editor else {
            return Ok(());
        };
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
                if let Some((start, end)) = editor.selection()
                    && let Some(text) = editor.selected_text()
                {
                    self.copy_text(start, end, text);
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
            // Neither has Rename Selected's list, with nothing beside it.
            EditorCommand::ToggleFullScreen
                if self.editor_only || self.rename_session.is_some() => {}
            EditorCommand::ToggleFullScreen => {
                editor.full_screen = !editor.full_screen;
                self.list_focus = false;
            }
            EditorCommand::Help => {
                self.help_open = true;
                self.help_page = EDITOR_HELP_PAGE;
            }
            EditorCommand::Rename => self.run_action(Action::Rename)?,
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

    /// Options > Wrap Lines: switches it for the open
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
                if let Some(session) = &mut self.rename_session
                    && session.list_file == path
                {
                    session.saved = true;
                }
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
                    if show {
                        pane.select_path(path);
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
        let session = self.rename_session.take();
        self.restore_view_before_editor();
        if let Some(session) = session {
            self.end_rename_session(session);
        }
    }

    /// The pane the editor had shows again what it showed before it.
    fn restore_view_before_editor(&mut self) {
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
                self.drop_rename_session();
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

    /// F2's git commands for `row`. The cursor stays in the group the file
    /// was in, on the next file there (the one before, if it was the
    /// last) — straight away, so F2 again goes on down the group — and
    /// follows the file to its new group only when that one's left empty,
    /// once git says where it is.
    fn run_stage(&mut self, row: git_diff::ChangeRow, root: &Path) {
        let action = git_diff::stage_action(&row);
        if self.run_change_commands(root, &row, action) {
            let verb = match action {
                git_diff::RowAction::Unstage => "Unstaged",
                _ => "Staged",
            };
            self.set_status(format!("{verb} {}", row.path));
            if let Some(changes) = &mut self.active_pane().changes {
                let others = changes.neighbours_in_group(&row);
                if let Some(next) = others.first() {
                    changes.select_in_group(&next.clone(), row.group);
                }
                changes.follow = Some(crate::pane::Follow {
                    path: row.path.clone(),
                    group: action.lands_in(&row),
                    stay: Some((row.group, others)),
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
            vec![(entry.leaf().to_string(), path)]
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
                                    // A directory open in the tree stays so.
                                    self.left.moved_path(&src, &dest);
                                    self.right.moved_path(&src, &dest);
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
                // In the tree, beside the row under the cursor.
                let target = self.active_pane_ref().cursor_dir().join(&name);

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
                // In the tree, onto what was made, which may be far from
                // the cursor.
                if matches!(kind, TextInputKind::MkDir | TextInputKind::NewFile)
                    && self.active_pane_ref().tree_active()
                {
                    self.active_pane().select_path(&target);
                }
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
            Dialog::ConfirmGit(request) => {
                let request = request.clone();
                self.dialog = Dialog::None;
                self.run_git_op(request);
            }
            Dialog::GitCommit(commit) => {
                let message = commit.field.text().trim().to_string();
                let request = commit.prep.request(&message);
                if message.is_empty() {
                    // Kept open, the field to type in.
                    self.focus_dialog_field();
                    self.set_notice("Type a commit message first".to_string());
                    return Ok(());
                }
                self.dialog = Dialog::None;
                self.run_git_op(request);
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
            Dialog::GitCommit(commit) => Some((&mut commit.field, &mut commit.editing)),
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
                | Dialog::GitCommit(_)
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

    /// Types `c` at the command line's cursor.
    pub fn command_line_push(&mut self, c: char) {
        self.command_line.insert(c);
    }

    pub fn command_line_backspace(&mut self) {
        self.command_line.backspace();
    }

    /// Whether the command line under the panes has the keyboard: nothing
    /// over the panes, and neither the editor nor the quick view holding it.
    pub fn command_line_has_keyboard(&self) -> bool {
        matches!(self.dialog, Dialog::None)
            && self.error_dialog.is_none()
            && self.archive_load.is_none()
            && !self.menu_open
            && !self.help_open
            && !self.logs_open
            && !self.about_open
            && !self.job_visible
            && self.quick_search.is_none()
            && !self.editor_has_focus()
            && !(self.quick_view && self.preview_focus)
    }

    /// The command line's own keys while something is typed on it:
    /// Left/Right (Ctrl: by word), Home/End and Delete move and edit there
    /// rather than in the pane. With nothing typed they're the pane's, as
    /// they always were. Returns whether the key was taken.
    pub fn command_line_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if self.command_line.is_empty() {
            return false;
        }
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        let field = &mut self.command_line;
        match code {
            KeyCode::Left if ctrl => field.move_word_left(),
            KeyCode::Right if ctrl => field.move_word_right(),
            KeyCode::Left => field.move_left(),
            KeyCode::Right => field.move_right(),
            KeyCode::Home => field.move_home(),
            KeyCode::End => field.move_end(),
            KeyCode::Delete => {
                field.delete();
            }
            _ => return false,
        }
        true
    }

    /// → with nothing typed on the command line: in the tree, opens the
    /// directory under the cursor, or steps into one already open.
    pub fn tree_right(&mut self) {
        let pane = self.active_pane();
        if pane.in_changes() {
            return;
        }
        if let Err(message) = pane.tree_right() {
            self.set_error(message);
        }
    }

    /// PgUp/PgDn's step in the active list: what it shows, both columns'
    /// rows in Two Columns.
    pub fn pane_page(&self) -> usize {
        match self.pane_hits(self.active).column_rows() {
            Some(rows) => 2 * rows,
            None => self.pane_visible_lines,
        }
    }

    /// ←/→ with nothing typed on the command line: in Two Columns, the
    /// same row of the column before or after (the list's first or last
    /// entry, if there's none that far); else the tree's (see `tree_left`
    /// and `tree_right`).
    pub fn pane_sideways(&mut self, right: bool) {
        let Some(rows) = self.pane_hits(self.active).column_rows() else {
            return if right {
                self.tree_right()
            } else {
                self.tree_left()
            };
        };
        let pane = self.active_pane();
        if right {
            pane.move_page_down(rows);
        } else {
            pane.move_page_up(rows);
        }
    }

    /// ← with nothing typed on the command line: in the tree, closes the
    /// directory under the cursor, or goes to the one it's listed under.
    pub fn tree_left(&mut self) {
        let pane = self.active_pane();
        if !pane.in_changes() {
            pane.tree_left();
        }
    }

    /// A click on the command line's typed text: the cursor goes to the
    /// character clicked (after the last one, past the end). Returns
    /// whether the click was there.
    pub fn click_command_line(&mut self, pos: ratatui::layout::Position) -> bool {
        let Some((area, start)) = self.command_line_hit else {
            return false;
        };
        if !area.contains(pos) || !self.command_line_has_keyboard() {
            return false;
        }
        let mut x = area.x;
        let mut index = start;
        for c in self.command_line.text().chars().skip(start) {
            let width = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16;
            if pos.x < x + width.max(1) {
                break;
            }
            x += width;
            index += 1;
        }
        self.command_line.set_cursor(index);
        true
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
        let command = self.command_line.text().trim().to_string();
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

/// A name two of `items` share, if they do: marked at different levels of
/// the tree, they'd go to the same place.
fn same_name_twice(items: &[(String, PathBuf)]) -> Option<&str> {
    let mut seen = std::collections::HashSet::new();
    items
        .iter()
        .map(|(name, _)| name.as_str())
        .find(|name| !seen.insert(*name))
}

/// The directory all of `items` are in, if it's one.
fn common_parent(items: &[(String, PathBuf)]) -> Option<PathBuf> {
    let mut parents = items.iter().map(|(_, path)| path.parent());
    let first = parents.next()??;
    parents
        .all(|parent| parent == Some(first))
        .then(|| first.to_path_buf())
}

#[cfg(test)]
mod tests;
