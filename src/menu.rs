use crate::app::Side;
use crate::pane::SortKey;

/// An item of the Left and Right menus, which act on that pane whichever
/// one is active (see `Action::Pane`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneItem {
    /// The listing with its Size, Date and Time columns (those switched on).
    Full,
    /// Names only, in one column: Full with no column.
    Brief,
    /// Brief's names in two columns, down the first and on down the
    /// second, as in Norton Commander; a switch, greyed in Full and in the
    /// tree, which keep one column.
    TwoColumns,
    /// The directories' contents listed below them, opened with →, along
    /// with Full or Brief.
    Tree,
    /// Full's columns, each on or off (ticking one in Brief is Full with
    /// just that one; unticking the last is Brief).
    Size,
    Date,
    Time,
    /// Sorted by this; again the other way when it's already the sort.
    Sort(SortKey),
    /// The listing read from disk again.
    Reread,
}

impl PaneItem {
    pub fn label(self) -> &'static str {
        match self {
            PaneItem::Full => "Full",
            PaneItem::Brief => "Brief",
            PaneItem::TwoColumns => "Two Columns",
            PaneItem::Tree => "Tree",
            PaneItem::Size => "Size",
            PaneItem::Date => "Date",
            PaneItem::Time => "Time",
            PaneItem::Sort(SortKey::Name) => "Name",
            PaneItem::Sort(SortKey::Extension) => "Extension (Type)",
            PaneItem::Sort(SortKey::Modified) => "Time",
            PaneItem::Sort(SortKey::Size) => "Size",
            PaneItem::Reread => "Re-read",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Open,
    Rename,
    Copy,
    Move,
    /// File > Decompress: the archive under the cursor, unpacked beside it
    /// into a directory named after it — or a single compressed file
    /// (`data.json.xz`), into the file it holds.
    Extract,
    /// File > Compress...: the marked entries, or the one under the cursor,
    /// packed into a new archive beside them.
    Pack,
    MkDir,
    NewFile,
    Delete,
    DeletePermanently,
    View,
    Edit,
    Help,
    Settings,
    About,
    ShowTerminal,
    /// Command > Swap Panels (Ctrl+U): the left and right sides change
    /// places, all they show along.
    SwapPanels,
    ShowLogs,
    QuickSearch,
    /// An item of the Left or Right menu, for that pane.
    Pane(Side, PaneItem),
    ShowProgress,
    /// Command > Git Changes (Ctrl+G): the repo's changes listed in the
    /// active pane, and back.
    GitChanges,
    /// Command > Git Fetch: the remote's new commits fetched (nothing
    /// local changes), in the background; never by pc on its own.
    GitFetch,
    /// Command > Git Commit: what's staged committed, with the message
    /// asked for.
    GitCommit,
    /// Command > Git Push: the branch's commits pushed to its upstream,
    /// once confirmed, in the background (see `git_remote`).
    GitPush,
    /// Command > Git Pull: the upstream's new commits, fast-forward only.
    GitPull,
    RenameSelected,
    SelectFile,
    SelectFiles,
    UnselectFiles,
    InvertSelection,
    Quit,
    /// The built-in editor's own: File > Save/Close and the Edit menu,
    /// shown only while it's open.
    Save,
    SaveAs,
    Close,
    /// Command > Open Editor: the built-in editor on no file yet.
    OpenEditor,
    WrapLines,
    /// Options > Hex View, with the quick view open: the file it shows as
    /// hex, or back (F3 with its keyboard).
    HexView,
    /// Options > Equal Panes: the divider between the two sides back in
    /// the middle, after a drag moved it.
    EqualPanes,
    SelectAll,
    Find,
    FindNext,
    /// Not an action: a horizontal divider between groups in a pulldown
    /// menu. Never enabled, so menu navigation steps over it.
    Separator,
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Action::Open => "Open",
            Action::Rename => "Rename",
            Action::Copy => "Copy",
            Action::Move => "Move",
            Action::Extract => "Decompress",
            Action::Pack => "Compress...",
            Action::MkDir => "MkDir",
            Action::NewFile => "New File",
            Action::Delete => "Delete",
            Action::DeletePermanently => "Delete Permanently",
            Action::View => "View",
            Action::Edit => "Edit",
            Action::Help => "Help",
            Action::Settings => "Settings",
            Action::About => "About",
            Action::ShowTerminal => "Show Terminal",
            Action::SwapPanels => "Swap Panels",
            Action::ShowLogs => "Show Logs",
            Action::QuickSearch => "Quick Search",
            Action::Pane(_, item) => item.label(),
            Action::ShowProgress => "Show Progress",
            Action::GitChanges => "Git Changes",
            Action::GitFetch => "Git Fetch",
            Action::GitPull => "Git Pull",
            Action::GitCommit => "Git Commit",
            Action::GitPush => "Git Push",
            Action::RenameSelected => "Rename Selected",
            Action::SelectFile => "Select File",
            Action::SelectFiles => "Select Files",
            Action::UnselectFiles => "Unselect Files",
            Action::InvertSelection => "Invert Selection",
            Action::Quit => "Quit",
            Action::Save => "Save",
            Action::SaveAs => "Save As...",
            Action::OpenEditor => "Open Editor",
            Action::Close => "Close",
            Action::WrapLines => "Wrap Lines",
            Action::HexView => "Hex View",
            Action::EqualPanes => "Equal Panes",
            Action::SelectAll => "Select All",
            Action::Find => "Find...",
            Action::FindNext => "Find Next",
            Action::Separator => "",
        }
    }

    /// The keybinding shown next to this action in the pulldown menu.
    /// Derived from `FN_KEYS` so the two never drift apart, with the couple
    /// of bindings that aren't plain F-keys (Open, New File) hardcoded.
    pub fn shortcut(&self) -> Option<&'static str> {
        match self {
            Action::Open => Some("Enter"),
            Action::NewFile => Some("Shift+F4"),
            Action::DeletePermanently => Some("Shift+F8"),
            Action::SelectFile => Some("Insert"),
            Action::ShowTerminal => Some("Ctrl+O"),
            Action::SwapPanels => Some("Ctrl+U"),
            Action::ShowLogs => Some("Ctrl+L"),
            Action::ShowProgress => Some("Ctrl+B"),
            Action::GitChanges => Some("Ctrl+G"),
            Action::QuickSearch => Some("Ctrl+F"),
            Action::Save => Some("Ctrl+S"),
            Action::Close => Some("Esc"),
            Action::SelectAll => Some("Ctrl+A"),
            Action::Find => Some("Ctrl+F"),
            Action::FindNext => Some("F3"),
            other => FN_KEYS
                .iter()
                .find(|fn_key| fn_key.action == Some(*other))
                .map(|fn_key| fn_key.key),
        }
    }
}

pub struct MenuCategory {
    pub title: &'static str,
    pub items: &'static [Action],
}

/// Options, the same in the file manager's menu bars (with the panes, the
/// quick view, the editor): Settings first, then the rest always in this
/// order, grayed out where they do nothing (see `App::action_enabled`)
/// instead of coming and going, so each item stays where the hand expects
/// it. `pce` has its own (`PCE_OPTIONS`): with no panes or quick view ever,
/// their items would only ever be gray there.
const OPTIONS: MenuCategory = MenuCategory {
    title: "Options",
    items: &[
        Action::Settings,
        Action::Separator,
        Action::WrapLines,
        Action::HexView,
        Action::EqualPanes,
    ],
};

const FILE: MenuCategory = MenuCategory {
    title: "File",
    // Ordered by keybinding (Enter, then F2..F8) to match the F1 help
    // screen, in groups split by separators.
    items: &[
        Action::Open,
        Action::Rename,
        Action::RenameSelected,
        Action::View,
        Action::Edit,
        Action::NewFile,
        Action::Separator,
        Action::Copy,
        Action::Move,
        Action::Pack,
        Action::Extract,
        Action::MkDir,
        Action::Separator,
        Action::Delete,
        Action::DeletePermanently,
        Action::Separator,
        Action::SelectFile,
        Action::SelectFiles,
        Action::UnselectFiles,
        Action::InvertSelection,
    ],
};

const COMMAND: MenuCategory = MenuCategory {
    title: "Command",
    // The ones most reached for first: Swap Panels, Quick Search, Open
    // Editor.
    items: &[
        Action::SwapPanels,
        Action::QuickSearch,
        Action::OpenEditor,
        Action::Separator,
        Action::GitChanges,
        Action::GitFetch,
        Action::GitPull,
        Action::GitCommit,
        Action::GitPush,
        Action::Separator,
        Action::ShowTerminal,
        Action::ShowLogs,
        Action::ShowProgress,
        Action::Separator,
        Action::About,
        Action::Quit,
    ],
};

/// Left and Right, as in Norton Commander: how that pane lists its
/// entries (Full or Brief, Brief in Two Columns, Full's columns, Tree),
/// its sort and Re-read — for that pane, whichever one is active.
const fn pane_items(side: Side) -> [Action; 15] {
    [
        Action::Pane(side, PaneItem::Full),
        Action::Pane(side, PaneItem::Brief),
        Action::Pane(side, PaneItem::TwoColumns),
        Action::Pane(side, PaneItem::Tree),
        Action::Separator,
        Action::Pane(side, PaneItem::Size),
        Action::Pane(side, PaneItem::Date),
        Action::Pane(side, PaneItem::Time),
        Action::Separator,
        Action::Pane(side, PaneItem::Sort(SortKey::Name)),
        Action::Pane(side, PaneItem::Sort(SortKey::Extension)),
        Action::Pane(side, PaneItem::Sort(SortKey::Modified)),
        Action::Pane(side, PaneItem::Sort(SortKey::Size)),
        Action::Separator,
        Action::Pane(side, PaneItem::Reread),
    ]
}

const LEFT_ITEMS: [Action; 15] = pane_items(Side::Left);
const RIGHT_ITEMS: [Action; 15] = pane_items(Side::Right);

const LEFT: MenuCategory = MenuCategory {
    title: "Left",
    items: &LEFT_ITEMS,
};

const RIGHT: MenuCategory = MenuCategory {
    title: "Right",
    items: &RIGHT_ITEMS,
};

pub const MENU_BAR: &[MenuCategory] = &[FILE, OPTIONS, COMMAND, LEFT, RIGHT];

/// The menu bar while the built-in editor is open: only what makes sense
/// there — the File and Command items for the panes would act on the
/// listing behind it, so they aren't offered at all. Left and Right stay
/// (how each pane lists its entries, for when it shows again), Settings
/// too (its dialog works over the editor, and the editor's own setting is
/// there), and so do Show Logs (where "Saved" lands), About and Quit, in
/// Command as everywhere else. Every title still starts with its own
/// letter, for the Alt+letter shortcuts.
pub const EDITOR_MENU_BAR: &[MenuCategory] = &[
    EDITOR_FILE,
    EDIT,
    OPTIONS,
    MenuCategory {
        title: "Command",
        items: &[
            Action::ShowLogs,
            Action::Separator,
            Action::About,
            Action::Quit,
        ],
    },
    LEFT,
    RIGHT,
];

/// File in the editor's menu bars (with the panes, and `pce`).
const EDITOR_FILE: MenuCategory = MenuCategory {
    title: "File",
    items: &[Action::Save, Action::SaveAs, Action::Rename, Action::Close],
};

const EDIT: MenuCategory = MenuCategory {
    title: "Edit",
    items: &[Action::SelectAll, Action::Find, Action::FindNext],
};

/// Options in `pce`: only what the editor on its own can use.
const PCE_OPTIONS: MenuCategory = MenuCategory {
    title: "Options",
    items: &[Action::Settings, Action::Separator, Action::WrapLines],
};

/// `pce`'s menu bar: the editor's, without what belongs to the file
/// manager around it (its logs, Left and Right, and the panes' and quick
/// view's options).
pub const PCE_MENU_BAR: &[MenuCategory] = &[
    EDITOR_FILE,
    EDIT,
    PCE_OPTIONS,
    MenuCategory {
        title: "Command",
        items: &[Action::About, Action::Quit],
    },
];

/// The menu bar to show: `EDITOR_MENU_BAR` while the editor has the
/// keyboard, `MENU_BAR` otherwise.
pub fn menu_bar(editing: bool) -> &'static [MenuCategory] {
    if editing { EDITOR_MENU_BAR } else { MENU_BAR }
}

pub struct FnKey {
    pub key: &'static str,
    pub label: &'static str,
    /// `None` means this key opens the pulldown menu instead of running an action directly.
    pub action: Option<Action>,
}

pub const FN_KEYS: &[FnKey] = &[
    FnKey {
        key: "F1",
        label: "Help",
        action: Some(Action::Help),
    },
    FnKey {
        key: "F2",
        label: "Rename",
        action: Some(Action::Rename),
    },
    FnKey {
        key: "F3",
        label: "View",
        action: Some(Action::View),
    },
    FnKey {
        key: "F4",
        label: "Edit",
        action: Some(Action::Edit),
    },
    FnKey {
        key: "F5",
        label: "Copy",
        action: Some(Action::Copy),
    },
    FnKey {
        key: "F6",
        label: "Move",
        action: Some(Action::Move),
    },
    FnKey {
        key: "F7",
        label: "MkDir",
        action: Some(Action::MkDir),
    },
    FnKey {
        key: "F8",
        label: "Delete",
        action: Some(Action::Delete),
    },
    FnKey {
        key: "F9",
        label: "Menu",
        action: None,
    },
    FnKey {
        key: "F10",
        label: "Quit",
        action: Some(Action::Quit),
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_menus_offer_only_the_editors_own_items() {
        let items: Vec<Action> = EDITOR_MENU_BAR
            .iter()
            .filter(|category| !matches!(category.title, "Left" | "Right"))
            .flat_map(|category| category.items.iter().copied())
            .filter(|&action| action != Action::Separator)
            .collect();
        assert_eq!(
            items,
            [
                Action::Save,
                Action::SaveAs,
                Action::Rename,
                Action::Close,
                Action::SelectAll,
                Action::Find,
                Action::FindNext,
                Action::Settings,
                Action::WrapLines,
                Action::HexView,
                Action::EqualPanes,
                Action::ShowLogs,
                Action::About,
                Action::Quit,
            ]
        );
        assert_eq!(Action::Close.shortcut(), Some("Esc"));
        // Options is the same with the panes and in the editor: Settings, a
        // separator, the rest; `pce` keeps only what it can use.
        for bar in [MENU_BAR, EDITOR_MENU_BAR] {
            let options = bar.iter().find(|c| c.title == "Options").unwrap();
            assert_eq!(
                options.items,
                [
                    Action::Settings,
                    Action::Separator,
                    Action::WrapLines,
                    Action::HexView,
                    Action::EqualPanes
                ]
            );
        }
        let pce = PCE_MENU_BAR.iter().find(|c| c.title == "Options").unwrap();
        assert_eq!(
            pce.items,
            [Action::Settings, Action::Separator, Action::WrapLines]
        );
        assert_eq!(menu_bar(true)[1].title, "Edit");
        assert_eq!(Action::Quit.shortcut(), Some("F10"));
    }

    fn titles(bar: &[MenuCategory]) -> Vec<&'static str> {
        bar.iter().map(|category| category.title).collect()
    }

    #[test]
    fn left_and_right_end_the_menu_bar() {
        assert_eq!(
            titles(menu_bar(false)),
            ["File", "Options", "Command", "Left", "Right"]
        );
        assert_eq!(
            titles(menu_bar(true)),
            ["File", "Edit", "Options", "Command", "Left", "Right"]
        );
        assert_eq!(titles(PCE_MENU_BAR), ["File", "Edit", "Options", "Command"]);
        // The same items, each for its own pane.
        for (bar, side) in [(MENU_BAR, Side::Left), (MENU_BAR, Side::Right)] {
            let title = if side == Side::Left { "Left" } else { "Right" };
            let menu = bar.iter().find(|c| c.title == title).unwrap();
            assert_eq!(menu.items, pane_items(side));
            assert!(menu.items.iter().all(|action| match action {
                Action::Pane(of, _) => *of == side,
                other => *other == Action::Separator,
            }));
        }
        // Sorting lives there only.
        for category in MENU_BAR
            .iter()
            .filter(|c| c.title != "Left" && c.title != "Right")
        {
            assert!(
                !category
                    .items
                    .iter()
                    .any(|action| matches!(action, Action::Pane(..))),
                "{}",
                category.title
            );
        }
        let labels: Vec<&str> = LEFT_ITEMS.iter().map(Action::label).collect();
        assert_eq!(
            labels,
            [
                "Full",
                "Brief",
                "Two Columns",
                "Tree",
                "",
                "Size",
                "Date",
                "Time",
                "",
                "Name",
                "Extension (Type)",
                "Time",
                "Size",
                "",
                "Re-read"
            ]
        );
    }

    #[test]
    fn the_command_menu_starts_with_swap_quick_search_and_the_editor() {
        let command = MENU_BAR.iter().find(|c| c.title == "Command").unwrap();
        let labels: Vec<&str> = command.items.iter().map(Action::label).collect();
        assert_eq!(
            labels,
            [
                "Swap Panels",
                "Quick Search",
                "Open Editor",
                "",
                "Git Changes",
                "Git Fetch",
                "Git Pull",
                "Git Commit",
                "Git Push",
                "",
                "Show Terminal",
                "Show Logs",
                "Show Progress",
                "",
                "About",
                "Quit"
            ]
        );
    }

    #[test]
    fn menu_titles_start_with_different_letters() {
        for bar in [MENU_BAR, EDITOR_MENU_BAR, PCE_MENU_BAR] {
            let mut letters: Vec<char> = bar
                .iter()
                .map(|category| category.title.chars().next().unwrap())
                .collect();
            letters.sort();
            letters.dedup();
            assert_eq!(letters.len(), bar.len());
        }
    }
}
