# Settings

[← Documentation](README.md)

Every switch in Options > Settings, its groups, and the Full info / Minimum
info preset.

Each setting is a switch between two sides. Up/Down move between them,
← and → pick the left or right side, Space flips it, Tab goes to the
buttons; Save (or Enter) keeps the changes, Esc or Cancel puts them back.

## Full info / Minimum info

The first switch moves a whole group together. When the group is mixed,
neither side is lit. A fresh install starts mixed (see the defaults below).

| Setting | Full info | Minimum info | Default |
|---|---|---|---|
| Column headers | Show column headers | No headers | Show |
| Status bars | Show status bars | Plain panes | Show |
| Prompt | Full path prompt | Folder name prompt | Folder name |
| Git status | Show git status | No git status | Show |
| Line numbers | Line numbers | No line numbers | No line numbers |
| Diff style | Git diff (+/-) | Readable diff | Readable diff |
| Hidden files | Show hidden files | Hide hidden files | Show |
| Editor view | Regular editor view | Focus mode editor | Regular |

Each of those can still be set on its own. Git status can't be switched
without `git` in `PATH`.

- **Column headers:** the column names above each pane; a click on one sorts
  (see [Panes](panes.md#left-and-right-menus)).
- **Status bars:** each pane's status row; Plain panes leave it out (the
  quick view then says what's shown on its bottom border).
- **Prompt:** the command line's prompt shows the active pane's full path,
  or only its folder name (`~` at home).
- **Git status:** markers, dimmed ignored files and the branch row (see
  [Git](git.md)).
- **Line numbers:** down the left of the quick view, the editor and diffs;
  in the editor the cursor's line is lit up too.
- **Diff style:** which diff a diff starts as; Ctrl+D switches (see
  [Git](git.md#diffs)).
- **Editor view:** focus mode hides the menu bar in the full-screen editor.

## Appearance

| Setting | Sides | Default |
|---|---|---|
| Colours | Classic NC colors / Terminal theme colors | Terminal theme |
| Syntax highlighting | Syntax highlighting / Plain text | On |
| Line number shading | Numbers on a shade / Numbers by a line | By a line |

Terminal theme colours follow the current Omarchy theme. Miss the blue?
Classic NC colors gives you this:

![Peter Commander in classic Norton Commander colors](nc.jpeg)

Syntax highlighting isn't offered in a build without the `syntax` feature.

## Behaviour

| Setting | Sides | Default |
|---|---|---|
| F3 | Built-in preview / External pager (`$PAGER`) | Built-in |
| F4 | Built-in editor / External editor (`$EDITOR`) | Built-in |
| Mouse | App mouse clicks / Terminal mouse | App |
| F8 | F8 moves to trash / F8 deletes permanently | Trash (no trash on Android) |
| Start directory | Restore last session / Start in launch dir | Launch dir |
| After a command | Return immediately / Wait for Enter | Wait for Enter |

- **Start directory:** with Restore last session the left pane starts where
  you left it; otherwise in the current directory. The right pane always
  starts where you left it. See [Starting](usage.md#where-the-panes-start).
- **Mouse:** see [Mouse](mouse.md).
- **F4:** File > Rename Selected goes by it too: its list of names opens in
  the built-in editor, or in `$EDITOR`.

## Not in the dialog

Wrap Lines (Options menu) is kept with the settings too, shared by the
editor and the quick view; off by default. Each pane's Left/Right menu
choices and the pane split are remembered as well.
