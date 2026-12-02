use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Widget, Wrap,
};

use crate::app::{
    App, ChangeConfirm, Dialog, DialogHit, DialogKind, EQUAL_SPLIT, PaneHits, SettingItem, Side,
};
use crate::bulk_rename::Plan;
use crate::editor::{self, Editor, Pos, ScreenRow};
use crate::git;
use crate::git_diff::RowAction;
use crate::image_preview::{ImagePreview, ImageState};
use crate::job::Job;
use crate::logging;
use crate::menu::{Action, FN_KEYS};
use crate::pack::PackDialog;
use crate::pane::{Pane, SortKey};
use crate::preview::{self, PreviewContent};
use crate::transfer::{TextField, Transfer};
use ratatui_image::Image;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn draw(frame: &mut Frame, app: &mut App) {
    // Recorded again by whichever is drawn.
    app.preview_title = Rect::default();
    app.editor_title = Rect::default();
    if app.editor.as_ref().is_some_and(|editor| editor.full_screen) {
        draw_full_screen_editor(frame, app);
    } else {
        draw_panels(frame, app);
    }
    if let Some((message, _)) = &app.flash {
        let area = frame.area();
        let row = Rect {
            y: area.bottom().saturating_sub(1),
            height: area.height.min(1),
            ..area
        };
        draw_flash(frame, row, message, app.classic_style);
        // The F-key bar under it, if that's where it went, takes no clicks.
        app.fn_key_tiles.retain(|(rect, _)| !rect.intersects(row));
    }
    draw_overlays(frame, app);
}

/// A flash message (`App::flash`) on the screen's bottom row — over the
/// F-key bar, or the editor's bottom border when it has the whole screen —
/// in the bar's label colours. Too long, what follows its `: ` gives way
/// from the left, as a long path in a title does (`Copied: …/src/main.rs`).
fn draw_flash(frame: &mut Frame, row: Rect, message: &str, classic_style: bool) {
    let style = if classic_style {
        Style::default()
            .fg(classic::FN_KEY_LABEL_FG)
            .bg(classic::FN_KEY_LABEL_BG)
    } else {
        Style::default().fg(Color::Black).bg(Color::Cyan)
    };
    let width = row.width.saturating_sub(2) as usize;
    let text = match message.split_once(": ") {
        Some((head, tail)) if Span::raw(message).width() > width => {
            let room = width.saturating_sub(Span::raw(head).width() + 2);
            format!("{head}: {}", fit_path_title(tail, room))
        }
        _ => message.to_string(),
    };
    frame.render_widget(Clear, row);
    frame.render_widget(Paragraph::new(format!(" {text}")).style(style), row);
}

/// Whether anything is open over the panes (or the editor), which then
/// can't have the cursor or a picture showing through.
fn overlay_open(app: &App) -> bool {
    app.menu_open
        || app.help_open
        || app.logs_open
        || app.about_open
        || app.job_visible
        || app.archive_load.is_some()
        || app.error_dialog.is_some()
        || !matches!(app.dialog, Dialog::None)
}

/// F4 a second time: the editor on the whole screen, under the menu bar as
/// everywhere else — or, with the "Focus mode editor" setting, alone, the
/// menu bar showing only while F9/Alt+letter has it open, over the
/// editor's title.
fn draw_full_screen_editor(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    app.left_pane_area = Rect::default();
    app.right_pane_area = Rect::default();
    app.split_handle = Rect::default();
    app.left_pane_hits = PaneHits::default();
    app.right_pane_hits = PaneHits::default();
    app.fn_key_tiles.clear();
    app.menu_bar_tiles.clear();
    app.menu_item_tiles.clear();
    let bar = Rect { height: 1, ..area };
    if app.editor_focus_mode {
        draw_editor_in(frame, area, app);
        if app.menu_open {
            draw_menu_bar(frame, bar, app);
        }
    } else {
        let below = Rect {
            y: area.y + bar.height.min(area.height),
            height: area.height.saturating_sub(1),
            ..area
        };
        draw_menu_bar(frame, bar, app);
        draw_editor_in(frame, below, app);
    }
    if app.menu_open {
        draw_menu_dropdown(frame, bar, app);
    }
}

/// `draw_editor` with what it needs from `app`, recording where it went for
/// the mouse.
fn draw_editor_in(frame: &mut Frame, area: Rect, app: &mut App) {
    let focused = !app.list_focus;
    let show_cursor = focused && !overlay_open(app);
    let classic_style = app.classic_style;
    let standalone = app.editor_only;
    let syntax = app.syntax_highlight;
    let line_numbers = app.line_numbers;
    let shaded_gutter = app.shaded_gutter;
    if let Some(editor) = app.editor.as_mut() {
        (app.editor_text_area, app.editor_title) = draw_editor(
            frame,
            area,
            editor,
            (classic_style, syntax, line_numbers, shaded_gutter),
            (focused, show_cursor),
            standalone,
        );
        app.editor_area = area;
    }
}

/// Records the quick view's size inside its frame in `area`, for scrolling:
/// its rows (less its status bar's, with `status_bar`), and the cells its
/// text has across — less the line numbers, if it shows them.
fn set_preview_size(app: &mut App, area: Rect, status_bar: bool) {
    let width = area.width.saturating_sub(2) as usize;
    let inner_height = area.height.saturating_sub(2);
    app.preview_visible_lines =
        inner_height.saturating_sub(preview_footer_rows(inner_height, status_bar)) as usize;
    app.preview_gutter = app.preview_line_gutter(width);
    app.preview_visible_width = width - app.preview_gutter;
}

/// Lowest screen height with the F-key bar at the bottom; below it its row
/// goes to the panes.
const KEY_BAR_MIN_HEIGHT: u16 = 12;
/// Narrowest screen with the F-key bar: narrower, too few keys would fit
/// to be worth the row, which goes to the panes.
const KEY_BAR_MIN_WIDTH: u16 = 30;
/// Lowest screen height with the menu bar always on top; below it the bar
/// shows only while the menu is open, over the panes' top row.
const MENU_BAR_MIN_HEIGHT: u16 = 11;
/// Lowest screen height with the panes' status row (and the line above it).
const PANE_STATUS_MIN_HEIGHT: u16 = 10;
/// Lowest screen height with the panes' column headers.
const PANE_HEADERS_MIN_HEIGHT: u16 = 7;
/// Lowest screen height with the command line always at the bottom; below
/// it the line shows only while there's something typed on it (or a quick
/// search), over the panes' bottom row.
const COMMAND_LINE_MIN_HEIGHT: u16 = 6;

/// Where the panel view's rows go on a screen this size: the shorter the
/// screen, the more it gives up — first the F-key bar, then the menu bar,
/// then the panes' status rows, their column headers and last the command
/// line. A narrow screen has no F-key bar either.
struct PanelLayout {
    /// The top row, where the menu bar goes — always there while the menu
    /// is open, over the panes when `menu_bar_shown` is off.
    menu_bar: Rect,
    menu_bar_shown: bool,
    panes: Rect,
    /// The command line's row — over the panes' bottom row when
    /// `command_line_shown` is off.
    command_line: Rect,
    command_line_shown: bool,
    key_bar: Option<Rect>,
    /// Whether the panes may keep their status row.
    pane_status: bool,
    /// Whether the panes may keep their column headers.
    pane_headers: bool,
}

impl PanelLayout {
    fn of(area: Rect) -> Self {
        let menu_bar_shown = area.height >= MENU_BAR_MIN_HEIGHT;
        let key_bar_shown = area.height >= KEY_BAR_MIN_HEIGHT && area.width >= KEY_BAR_MIN_WIDTH;
        let command_line_shown = area.height >= COMMAND_LINE_MIN_HEIGHT;
        let top = u16::from(menu_bar_shown).min(area.height);
        let bottom_rows = u16::from(command_line_shown) + u16::from(key_bar_shown);
        let row = |y: u16| Rect {
            y,
            height: 1.min(area.height),
            ..area
        };
        let command_line_y = area.y + area.height.saturating_sub(bottom_rows.max(1));
        Self {
            menu_bar: row(area.y),
            menu_bar_shown,
            panes: Rect {
                y: area.y + top,
                height: area.height.saturating_sub(top + bottom_rows),
                ..area
            },
            command_line: row(command_line_y),
            command_line_shown,
            key_bar: key_bar_shown.then(|| row(command_line_y + 1)),
            pane_status: area.height >= PANE_STATUS_MIN_HEIGHT,
            pane_headers: area.height >= PANE_HEADERS_MIN_HEIGHT,
        }
    }
}

/// Narrowest a side may be dragged to: still the name column and the
/// sizes in a listing, a few words a line in the quick view or the editor.
pub const MIN_SIDE_WIDTH: u16 = 20;

/// The panes' area split into the left and right sides, the left one
/// taking `permille` of its width — held so each side keeps
/// `MIN_SIDE_WIDTH`, and 50/50 on a screen too narrow for both to.
/// `EQUAL_SPLIT` gives exactly what the panes always had.
pub fn split_panes(area: Rect, permille: u16) -> (Rect, Rect) {
    let too_narrow = area.width < 2 * MIN_SIDE_WIDTH;
    let constraints = if permille == EQUAL_SPLIT || too_narrow {
        [Constraint::Percentage(50), Constraint::Percentage(50)]
    } else {
        let left = (u32::from(area.width) * u32::from(permille) + 500) / 1000;
        let left = (left as u16).clamp(MIN_SIDE_WIDTH, area.width - MIN_SIDE_WIDTH);
        [Constraint::Length(left), Constraint::Fill(1)]
    };
    let sides = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(area);
    (sides[0], sides[1])
}

/// The split that puts the left side's last column (its right border) at
/// `column`, for a drag of the divider over panes in `area`: `EQUAL_SPLIT`
/// where that's the middle, so the panes count as equal again.
pub fn split_at(area: Rect, column: u16) -> u16 {
    let width = u32::from(area.width.max(1));
    let left = u32::from(column.saturating_sub(area.x)) + 1;
    let permille = ((left * 1000 + width / 2) / width).clamp(1, 999) as u16;
    let (equal, _) = split_panes(area, EQUAL_SPLIT);
    // As drawn, held to the minimum widths.
    let (left, _) = split_panes(area, permille);
    if left.width == equal.width {
        EQUAL_SPLIT
    } else {
        // The share that draws as that width, the same either way round.
        let left = u32::from(left.width);
        ((left * 1000 + width / 2) / width) as u16
    }
}

/// Where `side`'s rows and headers are recorded.
fn pane_hits_mut(app: &mut App, side: Side) -> &mut PaneHits {
    match side {
        Side::Left => &mut app.left_pane_hits,
        Side::Right => &mut app.right_pane_hits,
    }
}

fn draw_panels(frame: &mut Frame, app: &mut App) {
    let layout = PanelLayout::of(frame.area());

    if layout.menu_bar_shown {
        draw_menu_bar(frame, layout.menu_bar, app);
    } else {
        // Nothing to click there until the menu opens over the panes.
        app.menu_bar_tiles.clear();
    }

    let (left, right) = split_panes(layout.panes, app.split);
    let panes = [left, right];
    app.split_handle = if layout.panes.width >= 2 * MIN_SIDE_WIDTH {
        Rect {
            x: left.right() - 1,
            width: 2,
            ..left
        }
    } else {
        Rect::default()
    };

    // -2 for the pane's own top/bottom border, and 2 more for the divider +
    // status footer row when that's on (see `draw_pane`), so PgUp/PgDn page
    // by exactly what's actually visible in the file listing.
    // Two listings of (nearly) the same width show the same columns; once
    // the divider's been dragged off the middle each shows what fits it.
    let shared_columns = left.width.abs_diff(right.width) <= 1;
    let mut look = PaneLook {
        columns_width: if shared_columns {
            left.width.min(right.width).saturating_sub(2)
        } else {
            u16::MAX
        },
        ..PaneLook::of(app)
    };
    // On a short screen the status row and the headers give their rows to
    // the listing; they return, as set, once there's room.
    look.show_totals &= layout.pane_status;
    look.show_headers &= layout.pane_headers;
    let header_rows = u16::from(look.show_headers);
    let footer_rows = if look.show_totals { 2 } else { 0 };
    app.pane_visible_lines = panes[0]
        .height
        .saturating_sub(2 + footer_rows + header_rows) as usize;
    app.left_pane_area = panes[0];
    app.right_pane_area = panes[1];
    // A side showing the quick view or the editor has no rows to click.
    app.left_pane_hits = PaneHits::default();
    app.right_pane_hits = PaneHits::default();

    if app.editor.is_some() {
        // The editor takes the other pane, like the quick view; the listing
        // beside it has the highlight only while it has the keyboard (Tab).
        let (list_area, editor_area) = match app.active {
            Side::Left => (panes[0], panes[1]),
            Side::Right => (panes[1], panes[0]),
        };
        let (pane, list_state) = match app.active {
            Side::Left => (&app.left, &mut app.left_list_state),
            Side::Right => (&app.right, &mut app.right_list_state),
        };
        let hits = draw_pane(frame, list_area, pane, app.list_focus, list_state, look);
        *pane_hits_mut(app, app.active) = hits;
        draw_editor_in(frame, editor_area, app);
    } else if app.quick_view {
        // Graphics sit on top of the text grid and don't mix with anything
        // drawn over them, so a picture steps aside for the duration.
        let covered = overlay_open(app);
        match app.active {
            Side::Left => {
                set_preview_size(app, panes[1], look.show_totals);
                app.left_pane_hits = draw_pane(
                    frame,
                    panes[0],
                    &app.left,
                    !app.preview_focus,
                    &mut app.left_list_state,
                    look,
                );
                draw_preview_pane(
                    frame,
                    panes[1],
                    &app.left,
                    PreviewLook::of(app, covered, look.show_totals),
                    &mut app.image_preview,
                    app.preview_find.as_ref(),
                    &mut app.preview_title,
                );
            }
            Side::Right => {
                set_preview_size(app, panes[0], look.show_totals);
                draw_preview_pane(
                    frame,
                    panes[0],
                    &app.right,
                    PreviewLook::of(app, covered, look.show_totals),
                    &mut app.image_preview,
                    app.preview_find.as_ref(),
                    &mut app.preview_title,
                );
                app.right_pane_hits = draw_pane(
                    frame,
                    panes[1],
                    &app.right,
                    !app.preview_focus,
                    &mut app.right_list_state,
                    look,
                );
            }
        }
    } else {
        app.left_pane_hits = draw_pane(
            frame,
            panes[0],
            &app.left,
            app.active == Side::Left,
            &mut app.left_list_state,
            look,
        );
        app.right_pane_hits = draw_pane(
            frame,
            panes[1],
            &app.right,
            app.active == Side::Right,
            &mut app.right_list_state,
            look,
        );
    }

    if layout.command_line_shown {
        draw_command_line(frame, layout.command_line, app);
    } else if !app.command_line.is_empty() || app.quick_search.is_some() {
        // Typing still goes to the command line; while it has something
        // on it, it shows over the panes' bottom row, like the menu bar
        // over their top one.
        frame.render_widget(Clear, layout.command_line);
        draw_command_line(frame, layout.command_line, app);
    }
    match layout.key_bar {
        Some(area) => draw_fn_key_bar(frame, area, app),
        None => app.fn_key_tiles.clear(),
    }

    if app.menu_open {
        // Like NC with its bar hidden: F9 brings the bar up over the top
        // row for as long as the menu is open.
        if !layout.menu_bar_shown {
            // The bar's own paragraph only restyles the cells past its
            // titles: without this the pane border would show through.
            frame.render_widget(Clear, layout.menu_bar);
            draw_menu_bar(frame, layout.menu_bar, app);
        }
        draw_menu_dropdown(frame, layout.menu_bar, app);
    }
}

/// Dialogs and boxes over everything else, in either layout.
fn draw_overlays(frame: &mut Frame, app: &mut App) {
    // The topmost box drawn takes the clicks: each one drawn replaces
    // what the one under it left.
    let mut tiles = match &app.dialog {
        Dialog::Confirm { kind, items } => draw_confirm_dialog(
            frame,
            app.classic_style,
            *kind,
            &item_summary(items),
            app.dialog_cancel_focused,
        ),
        Dialog::Transfer(transfer) => draw_transfer_dialog(
            frame,
            app.classic_style,
            transfer,
            app.dialog_cancel_focused,
        ),
        Dialog::Pack(pack) => {
            draw_pack_dialog(frame, app.classic_style, pack, app.dialog_cancel_focused)
        }
        Dialog::TextInput {
            kind,
            field,
            editing,
        } => draw_input_dialog(
            frame,
            app.classic_style,
            kind.title(),
            kind.prompt(),
            field,
            *editing,
            app.dialog_cancel_focused,
        ),
        Dialog::Rename {
            field,
            editing,
            src,
        } => {
            let old_name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            draw_input_dialog(
                frame,
                app.classic_style,
                "Rename",
                &format!("Rename \"{old_name}\" to:"),
                field,
                *editing,
                app.dialog_cancel_focused,
            )
        }
        Dialog::ConfirmRenameSelected { dir, plan } => draw_rename_selected_dialog(
            frame,
            app.classic_style,
            &dir.display().to_string(),
            plan,
            app.dialog_cancel_focused,
        ),
        Dialog::UnsavedChanges { focused, .. } => {
            let name = app
                .editor
                .as_ref()
                .map_or_else(|| "the file".to_string(), Editor::file_name);
            draw_unsaved_dialog(frame, app.classic_style, &name, *focused)
        }
        Dialog::ConfirmSaveAs { target } => {
            let name = target.file_name().map_or_else(
                || target.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            draw_save_over_dialog(frame, app.classic_style, &name, app.dialog_cancel_focused)
        }
        Dialog::ConfirmQuit => draw_quit_dialog(
            frame,
            app.classic_style,
            app.job.as_ref(),
            app.dialog_cancel_focused,
        ),
        Dialog::Settings { selected, .. } => draw_settings_dialog(frame, app, *selected),
        Dialog::ConfirmChange(confirm) => {
            draw_change_confirm_dialog(frame, app.classic_style, confirm, app.dialog_cancel_focused)
        }
        Dialog::None => Vec::new(),
    };

    if app.job_visible
        && let Some(job) = &app.job
    {
        tiles = draw_job_dialog(frame, app, job);
    }

    if let Some(load) = &app.archive_load {
        tiles = draw_archive_load_dialog(frame, app.classic_style, &load.path);
    }

    if app.help_open {
        tiles = draw_help(frame, app.classic_style, app.help_page);
    }

    if app.logs_open {
        tiles = draw_logs(frame, app.classic_style);
    }

    if app.about_open {
        tiles = draw_about(frame, app.classic_style);
    }

    if let Some(message) = &app.error_dialog {
        if app.error_dialog_is_notice {
            tiles = draw_notice_dialog(frame, app.classic_style, message);
        } else {
            tiles = draw_error_dialog(frame, app.classic_style, message);
        }
    }
    app.dialog_tiles = tiles;
}

/// A blocking "in your face" popup for `App::set_error` — unlike a routine
/// confirmation, an error demands a keypress to dismiss (any key, handled in
/// `main.rs`) so it can't be missed the way the log-only status line can.
/// Same double-bordered box as every other dialog, in the classic red of
/// Norton Commander's error boxes.
fn draw_error_dialog(frame: &mut Frame, classic_style: bool, message: &str) -> DialogTiles {
    draw_message_box(frame, &error_palette(classic_style), "Error", message)
}

/// `App::set_notice`: the error box's shape, in the ordinary dialog colors.
fn draw_notice_dialog(frame: &mut Frame, classic_style: bool, message: &str) -> DialogTiles {
    draw_message_box(frame, &dialog_palette(classic_style), "Note", message)
}

fn draw_message_box(
    frame: &mut Frame,
    pal: &DialogPalette,
    title: &str,
    message: &str,
) -> DialogTiles {
    let wrap_width = (frame.area().width as usize)
        .saturating_sub(16)
        .clamp(20, 64);
    let lines = wrap_message(message, wrap_width)
        .into_iter()
        .map(|line| {
            DialogLine::Text(Line::from(Span::styled(
                line,
                Style::default().fg(pal.fg).add_modifier(Modifier::BOLD),
            )))
        })
        .collect();
    let sections = vec![lines, vec![button_row(&[("OK", true)], pal)]];
    draw_dialog_box(frame, pal, title, sections, 0)
}

/// Greedy word-wrap to at most `width` columns per line — good enough for
/// short error messages, no need for the full richness of a text-shaping
/// crate here.
fn wrap_message(message: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in message.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.len() + 1 + word.len() <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// The F1 help pages: a title and its lines. Left/Right flip between them.
const HELP_PAGES: &[(&str, &[&str])] = &[
    (
        "Function keys",
        &[
            "F1        Help          This screen",
            "F2        Rename        Rename the selected entry",
            "F3        View          Quick view (or $PAGER, per Settings)",
            "F4        Edit          Edit the file (built-in, or $EDITOR)",
            "Shift+F4  New File      Create a new empty file",
            "F5        Copy          Copy selection/marked to the other pane",
            "F6        Move          Move selection/marked to the other pane",
            "F7        MkDir         Create a new directory",
            "F8        Delete        Move to trash (or delete, per Settings)",
            "Shift+F8  Delete        Delete permanently",
            "F9        Menu          Open the pulldown menu",
            "F10       Quit          Quit Peter Commander",
            "",
            "In windows with a name or path, typing edits it. Up enters the",
            "field (Left/Right move the cursor), Down goes to the buttons.",
            "F5/F6: a new name copies beside a same-named file.",
        ],
    ),
    (
        "Shortcuts and navigation",
        &[
            "Ctrl+F    Quick Search   Jump to a name by typing part of it",
            "Ctrl+B    Progress       Show a copy/move running in background",
            "Ctrl+O    Terminal       Reveal the terminal under the panels",
            "Ctrl+L    Show Logs      Recent status and error messages",
            "Ctrl+Q    Quit           Same as F10",
            "Alt+F1    Left = Right   Point left pane at right pane's dir",
            "Alt+F2    Right = Left   Point right pane at left pane's dir",
            "Alt+F/O/C Menu           Open the File/Options/Command menu",
            "Ctrl+G    Git Changes    The repo's changes (see the Git page)",
            "",
            "Tab       Switch the active pane",
            "Up/Down   Move the selection",
            "Home/End  Jump to the top/bottom of the listing",
            "PgUp/PgDn Move by one screenful",
            "Insert    Mark/unmark the entry and move down",
        ],
    ),
    (
        "Built-in editor",
        &[
            "F4 opens the file in the other pane; F4 again: full screen.",
            "Tab: keys to the list beside it (F4 edits, F3 views) and back.",
            "Esc clears a selection, or else closes the editor (also there).",
            "Closing and quitting ask first about unsaved changes.",
            "Ctrl+S        Save           Ctrl+Z/Y      Undo/redo",
            "F2            Rename the file  File menu    Save As...",
            "Ctrl+A        Select all     Ctrl+C/X/V    Copy/cut/paste",
            "Shift+arrows  Select         Ctrl+\u{2190}/\u{2192}      Move by word",
            "Home/End      Line start/end Ctrl+Home/End File start/end",
            "Tab (full sc.) 4 spaces      Shift+Tab     Remove 4 spaces",
            "Ctrl+Bksp/Del Delete a word  F9, Alt+E     Menu, Edit menu",
            "Ctrl+F        Find           F3/Shift+F3   Next/previous",
            "Ctrl+G        Go to line     12, or 12:5 for line and column",
            "In Find, typing searches as you go (case doesn't matter);",
            "Enter keeps the match selected, Esc clears it; F3 goes on.",
            "Wrap Lines (Edit or Options) wraps long lines, F3's as well.",
            "Code is coloured as in F3 (Settings: Syntax highlighting).",
            "Settings: Line numbers shows them down the left, F3's too.",
            "Command > Open Editor: a new, untitled text. Line endings",
            "are kept (a stray CR shows as \u{240d}). Settings: External editor",
            "sends F4 to $EDITOR; Focus mode hides the bar full screen.",
        ],
    ),
    (
        "Tips",
        &[
            "Type anywhere to fill the command line; Enter runs it in the",
            "active pane's directory, or opens the selection if it's empty.",
            "Esc clears it, or closes F3's view. A paste never runs it:",
            "only its first line goes in, to check and run with Enter.",
            "",
            "Command > Sort by Name/Type/Size/Date sorts the active pane;",
            "picking the same sort again reverses it. Each pane keeps its",
            "own sort (shown top right, e.g. [Size\u{2193}]), saved on quit.",
            "",
            "File > Rename Selected (two or more marked) edits the names in",
            "$EDITOR, one per line, and asks before renaming.",
            "",
            "Copy/Move show a progress window: Esc or [ Background ] lets it",
            "run while you work; Ctrl+B shows it again.",
            "",
            "Tab onto the F3 preview: see the Quick view page.",
            "Mouse: scroll a pane or the preview, click the menu or a key.",
        ],
    ),
    (
        "Quick view",
        &[
            "F3 shows the file under the cursor in the other pane; Tab",
            "gives it the keys: arrows, PgUp/PgDn and Home/End scroll it,",
            "\u{2190}/\u{2192} sideways (unwrapped). Ctrl+F finds in the text,",
            "F3/Shift+F3 next/previous, Esc clears. F4 edits the file;",
            "Esc closes the view (or Tab back and F3, as it opened).",
            "Ctrl+G goes to a line (in hex: an offset, as F5); Settings:",
            "Line numbers shows them down the left of the text.",
            "Code is coloured by its syntax, known from the file's name or",
            "first line (Settings: Syntax highlighting); lines over 16 KB",
            "stay plain.",
            "The bottom line counts a text's lines and words (n+: of",
            "the first 1 MB only), a diff's added and removed lines.",
            "",
            "A binary file shows as hex: offset, bytes and their characters",
            "(as in DOS, code page 437), 16 bytes a row or 8 when narrow.",
            "With the keys on the preview:",
            "F3        Hex/Text      Switch a text file to hex and back",
            "F5        Goto          Go to 0x1A40, 1A40h, 6720 or 50%",
            "Options > Hex View does what F3 does. Another file starts",
            "as it comes again. The bottom line shows where you are.",
            "",
            "A file on disk scrolls through to its end, however big; in an",
            "archive or a .xz/.gz, hex covers the first 1 MB. Find in hex",
            "isn't there yet.",
        ],
    ),
    (
        "Archives",
        &[
            "Enter on a .zip, .tar, .tar.gz/.tgz or .tar.xz/.txz opens it",
            "like a directory, read-only: the title shows foo.zip/sub/dir.",
            "Enter goes into its directories; \"..\" at its top goes back,",
            "the cursor on the archive file.",
            "",
            "F5        Copy          Copy marked/selected out of the archive",
            "F3        View          Quick view of a file in it (hex: 1 MB)",
            "F3 on a single foo.json.xz or foo.gz shows it decompressed;",
            "Enter there only says so: it's one file, not an archive.",
            "File > Decompress writes it out as foo.json beside it (the",
            "path can be changed), keeping the .xz/.gz; if foo.json is",
            "there already, it asks before replacing it.",
            "",
            "Nothing changes an archive: F2, F4, F6, F7, F8 and New File are",
            "greyed out inside one, and Copy/Move into one are too.",
            "F5 on an archive file outside it copies the file itself.",
            "",
            "File > Decompress unpacks the archive under the cursor beside it,",
            "into foo/ for foo.tar.gz; one holding a single directory or",
            "file gives just that. If it's there already, it asks first.",
            "",
            "Links, devices and names that would land outside the target",
            "(absolute or with ..) are left out, never extracted.",
        ],
    ),
    (
        "Compressing",
        &[
            "File > Compress... packs the marked entries (or the one under the",
            "cursor) into a new archive beside them, in this directory.",
            "",
            "It's named after the entry (or this directory, for several);",
            "typing edits the name. The format row is between the name",
            "and the buttons (Up/Down): Left/Right there pick zip or",
            "tar.gz, and the name's extension follows. The format picked",
            "is offered first next time.",
            "",
            "Directories go in with all under them, the paths starting",
            "here (photos/sub/a.jpg); dates and permissions are kept.",
            "A tar.gz keeps symlinks as links, a zip leaves them out;",
            "devices and FIFOs never go in (what's left out is in the log, Ctrl+L).",
            "",
            "A name already taken asks first: Overwrite or Cancel.",
            "Cancelled or failed, nothing is written and an old file of",
            "that name stays. Done, the cursor is on the new archive.",
        ],
    ),
    (
        "Git",
        &[
            "In a git repo changed names get a letter: M modified, A added,",
            "R renamed, D deleted, ? untracked, U conflict (a directory:",
            "what changed under it); ignored ones are dimmed. The row below",
            "shows the branch and the repo's changes. Settings: Git status.",
            "",
            "Ctrl+G    Git Changes   Changed files under Staged, Changes and",
            "          (or Command)  Untracked; staged and changed: in both",
            "                        Then Unpushed: commits not on origin yet",
            "Enter     Go to file    The listing, in its directory, on it",
            "          (commit)      Its files; F3 shows a diff, .. goes back",
            "F2        Stage         Stage the file; on a staged one: Unstage.",
            "                        A conflict with markers left asks first",
            "F3        Diff          Its diff: staged, unstaged or a new file",
            "F4        Edit          Edit the file, while it's there",
            "F8        Discard       Asks first: undo its changes (staged:",
            "                        back to HEAD); new files go to the trash",
            "Esc       Back          The listing as it was (Ctrl+G as well)",
            "",
            "F3 on a changed file in the listing shows its diff with HEAD.",
            "Ctrl+D in a diff: readable (no +/-, coloured bands, a line",
            "\u{2500}\u{2500} line 12 for each hunk) or git's own; Settings picks",
            "the one to start with. Ctrl+G there: a line of the new file.",
            "The view follows git by itself, with Git status off as well.",
        ],
    ),
];

pub const HELP_PAGE_COUNT: usize = HELP_PAGES.len();

fn draw_help(frame: &mut Frame, classic_style: bool, page: usize) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let (_, body) = HELP_PAGES[page.min(HELP_PAGES.len() - 1)];

    // Every page gets the same height and width, so flipping pages doesn't
    // make the box jump around.
    let rows = HELP_PAGES
        .iter()
        .map(|(_, lines)| lines.len())
        .max()
        .unwrap_or(0);
    // The titles count too, so a long page title can't widen just its page.
    let widest = HELP_PAGES
        .iter()
        .flat_map(|(_, lines)| lines.iter())
        .map(|line| line.chars().count())
        .chain((0..HELP_PAGES.len()).map(|idx| help_title(idx).chars().count() + 4))
        .max()
        .unwrap_or(0);
    let min_width = (widest + 2 * DIALOG_PAD + 2) as u16 + 2 * OUTER_PAD_X;

    let mut lines: Vec<DialogLine> = body
        .iter()
        .map(|line| DialogLine::Text(Line::from(Span::styled(*line, Style::default().fg(pal.fg)))))
        .collect();
    while lines.len() < rows {
        lines.push(DialogLine::Text(Line::from("")));
    }

    // "← ● ○ ○ →   any other key closes": the arrows turn the page, a
    // mark goes to its page and the words close the box, clicked.
    let plain = Style::default().fg(pal.fg);
    let last = HELP_PAGES.len() - 1;
    let mut spans = vec![Span::styled("\u{2190}", plain), Span::raw(" ")];
    let mut hits = vec![(Some(0), DialogHit::Page(page.saturating_sub(1)))];
    for idx in 0..HELP_PAGES.len() {
        let mark = if idx == page { "\u{25cf}" } else { "\u{25cb}" };
        hits.push((Some(spans.len()), DialogHit::Page(idx)));
        spans.push(Span::styled(mark, plain.add_modifier(Modifier::BOLD)));
        spans.push(Span::raw(" "));
    }
    hits.push((Some(spans.len()), DialogHit::Page((page + 1).min(last))));
    spans.push(Span::styled("\u{2192}", plain));
    spans.push(Span::raw("   "));
    hits.push((Some(spans.len()), DialogHit::Close));
    spans.push(Span::styled("any other key closes", plain));
    let footer = DialogLine::Clickable(Box::new(DialogLine::Centered(Line::from(spans))), hits);

    // The program and version head every page, above the page's own lines.
    let heading = DialogLine::Centered(Line::from(Span::styled(
        format!("{PROGRAM_NAME} {}", env!("CARGO_PKG_VERSION")),
        Style::default().fg(pal.fg).add_modifier(Modifier::BOLD),
    )));

    draw_dialog_box(
        frame,
        &pal,
        &help_title(page),
        vec![vec![heading], lines, vec![footer]],
        min_width,
    )
}

/// The F1 box title for `page`, e.g. "Help — Tips (3/3)".
fn help_title(page: usize) -> String {
    let (title, _) = HELP_PAGES[page.min(HELP_PAGES.len() - 1)];
    format!("Help \u{2014} {title} ({}/{})", page + 1, HELP_PAGES.len())
}

/// Color palette for the big double-bordered dialog frame shared by every
/// modal (Copy/Move/Delete confirm, Rename, MkDir/New file, Quit). The
/// *shape* — double border, sectioned content, a `[ Button ]` row — is the
/// same in both modes; only the colors swap: `classic_style` uses the fixed
/// retro gray/teal DOS palette, otherwise everything follows the terminal's
/// own theme colors.
struct DialogPalette {
    bg: Color,
    fg: Color,
    border_fg: Color,
    field_bg: Color,
    field_fg: Color,
    button_default_bg: Color,
    button_default_fg: Color,
}

fn dialog_palette(classic_style: bool) -> DialogPalette {
    if classic_style {
        DialogPalette {
            bg: classic::DIALOG_BG,
            fg: classic::DIALOG_FG,
            border_fg: classic::DIALOG_BORDER_FG,
            field_bg: classic::HIGHLIGHT_BG,
            field_fg: classic::HIGHLIGHT_FG,
            button_default_bg: classic::HIGHLIGHT_BG,
            button_default_fg: classic::HIGHLIGHT_FG,
        }
    } else {
        DialogPalette {
            bg: Color::Black,
            fg: Color::White,
            border_fg: Color::Cyan,
            field_bg: Color::Cyan,
            field_fg: Color::Black,
            button_default_bg: Color::Cyan,
            button_default_fg: Color::Black,
        }
    }
}

/// Error boxes: the classic white-on-red Norton Commander alert, or — when
/// following the terminal theme — the usual dialog colors with a red frame.
fn error_palette(classic_style: bool) -> DialogPalette {
    let red = Color::Rgb(170, 0, 0);
    let white = Color::Rgb(255, 255, 255);
    if classic_style {
        DialogPalette {
            bg: red,
            fg: white,
            border_fg: white,
            field_bg: white,
            field_fg: red,
            button_default_bg: white,
            button_default_fg: red,
        }
    } else {
        DialogPalette {
            border_fg: Color::Red,
            button_default_bg: Color::Red,
            button_default_fg: Color::White,
            ..dialog_palette(false)
        }
    }
}

/// One line of dialog content. `Field` is padded to the dialog's full inner
/// width when rendered so its background fills the whole row, like the
/// highlighted destination/input bar in classic Norton Commander dialogs;
/// `Text`/`Centered` are rendered as-is (`Centered` for the button row).
enum DialogLine<'a> {
    Text(Line<'a>),
    Field {
        content: Vec<Span<'a>>,
        fill_bg: Color,
    },
    Centered(Line<'a>),
    /// A line with parts that take clicks: each `(span, hit)` names one of
    /// the line's own spans by index, or the whole line (a field's bar) for
    /// `None`. The frame records where they land as it draws them.
    Clickable(Box<DialogLine<'a>>, Vec<(Option<usize>, DialogHit)>),
}

/// Where the clickable parts of a drawn dialog landed (see
/// `App::dialog_tiles`).
type DialogTiles = Vec<(Rect, DialogHit)>;

impl DialogLine<'_> {
    fn natural_width(&self) -> usize {
        match self {
            DialogLine::Text(line) | DialogLine::Centered(line) => line.width(),
            DialogLine::Field { content, .. } => {
                content.iter().map(Span::width).sum::<usize>() + 2 * DIALOG_PAD
            }
            DialogLine::Clickable(line, _) => line.natural_width(),
        }
    }
}

fn button_row<'a>(buttons: &[(&'a str, bool)], pal: &DialogPalette) -> DialogLine<'a> {
    let mut spans = Vec::new();
    for (idx, (label, is_default)) in buttons.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw("   "));
        }
        let style = if *is_default {
            Style::default()
                .bg(pal.button_default_bg)
                .fg(pal.button_default_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(pal.fg)
        };
        spans.push(Span::styled(format!("[ {label} ]"), style));
    }
    let hits = (0..buttons.len())
        .map(|idx| (Some(2 * idx), DialogHit::Button(idx)))
        .collect();
    DialogLine::Clickable(Box::new(DialogLine::Centered(Line::from(spans))), hits)
}

/// Renders `sections` stacked inside a double-bordered box, each section
/// separated by a full-width single-line divider that tees into the border
/// (`╟──────╢`) — the "big, proud" classic dialog look the whole family of
/// modals shares.
/// 1-column margin of dialog background kept between the border and the
/// content on every side (except the divider rows, which deliberately span
/// edge-to-edge to tee into the border).
const DIALOG_PAD: usize = 1;

/// A second margin of dialog background *outside* the border too, between
/// it and whatever's behind the dialog — so the border never sits flush
/// against the panes/shadow. Wider on the sides than top/bottom, matching
/// the reference look.
const OUTER_PAD_X: u16 = 2;
const OUTER_PAD_Y: u16 = 1;

fn draw_dialog_frame(
    frame: &mut Frame,
    classic_style: bool,
    title: &str,
    sections: Vec<Vec<DialogLine>>,
    min_half_screen: bool,
) -> DialogTiles {
    // Never narrower than half the screen, however short the content is —
    // applied to the full outer footprint, border pad included. Quit opts
    // out, staying sized to its (short) content instead.
    let min_width = if min_half_screen {
        frame.area().width / 2
    } else {
        0
    };
    draw_dialog_box(
        frame,
        &dialog_palette(classic_style),
        title,
        sections,
        min_width,
    )
}

/// `draw_dialog_frame` with an explicit palette (e.g. the red error box)
/// and minimum outer width.
fn draw_dialog_box(
    frame: &mut Frame,
    pal: &DialogPalette,
    title: &str,
    sections: Vec<Vec<DialogLine>>,
    min_width: u16,
) -> DialogTiles {
    let content_width = sections
        .iter()
        .flat_map(|section| section.iter())
        .map(DialogLine::natural_width)
        .max()
        .unwrap_or(0)
        .max(title.chars().count() + 4);
    let box_width = content_width as u16 + 2 * DIALOG_PAD as u16 + 2;
    let total_width = (box_width + 2 * OUTER_PAD_X)
        .max(min_width)
        .min(frame.area().width);
    let width = total_width.saturating_sub(2 * OUTER_PAD_X);
    let inner_width = width.saturating_sub(2) as usize;

    // Block's own left/right border glyph is drawn independently for every
    // row, including this one, so the divider's content can't include `╠`/
    // `╣` itself (that would double up with the border's `║`) — it's plain
    // `═` here, and the two edge cells get patched to `╠`/`╣` after the
    // paragraph is rendered, to actually tee into the border.
    let divider = Line::from(Span::styled(
        "─".repeat(inner_width),
        Style::default().fg(pal.border_fg),
    ));

    // On a screen too short for the whole box, the outer pad goes first,
    // then lines of the middle sections, so the frame, the heading and the
    // buttons/footer stay whole.
    let screen_height = frame.area().height;
    let kept = fit_sections(
        &sections.iter().map(Vec::len).collect::<Vec<_>>(),
        screen_height.saturating_sub(2) as usize,
    );
    let sections: Vec<Vec<DialogLine>> = sections
        .into_iter()
        .zip(kept)
        .filter(|(_, keep)| *keep > 0)
        .map(|(mut section, keep)| {
            section.truncate(keep);
            section
        })
        .collect();
    let divider_count = sections.len().saturating_sub(1);
    let content_height: usize = sections.iter().map(Vec::len).sum();
    let box_height = ((content_height + divider_count + 2) as u16).min(screen_height);
    let pad_y = if box_height + 2 * OUTER_PAD_Y <= screen_height {
        OUTER_PAD_Y
    } else {
        0
    };
    let total_height = box_height + 2 * pad_y;
    let height = box_height;

    let outer_area = Rect {
        x: (frame.area().width.saturating_sub(total_width)) / 2,
        y: (frame.area().height.saturating_sub(total_height)) / 2,
        width: total_width,
        height: total_height,
    };
    let area = Rect {
        x: outer_area.x + OUTER_PAD_X,
        y: outer_area.y + pad_y,
        width,
        height,
    };

    let block = Block::default()
        .title_top(Line::from(format!(" {title} ")).centered())
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(pal.border_fg))
        .style(Style::default().bg(pal.bg).fg(pal.fg));

    let mut lines: Vec<Line> = Vec::new();
    let mut divider_rows: Vec<u16> = Vec::new();
    // Clickable parts as (content row, first cell, width, hit), relative to
    // the box's inside; placed on the screen once the box is.
    let mut hit_cells: Vec<(u16, usize, usize, DialogHit)> = Vec::new();
    for (idx, section) in sections.into_iter().enumerate() {
        if idx > 0 {
            divider_rows.push(lines.len() as u16);
            lines.push(divider.clone());
        }
        for dialog_line in section {
            let (dialog_line, hits) = match dialog_line {
                DialogLine::Clickable(line, hits) => (*line, hits),
                line => (line, Vec::new()),
            };
            // Every line is laid out from the left edge, one span of
            // padding first, so where a span lands is the sum of the
            // widths before it — the same numbers the click goes by.
            let line = match dialog_line {
                DialogLine::Text(mut line) => {
                    line.spans.insert(
                        0,
                        Span::styled(" ".repeat(DIALOG_PAD), Style::default().bg(pal.bg)),
                    );
                    line
                }
                DialogLine::Centered(mut line) => {
                    // As ratatui centers a line.
                    let offset = (inner_width / 2).saturating_sub(line.width() / 2);
                    line.spans.insert(0, Span::raw(" ".repeat(offset)));
                    line
                }
                DialogLine::Field { content, fill_bg } => {
                    let content_width: usize = content.iter().map(Span::width).sum();
                    let mut spans = vec![Span::styled(
                        " ".repeat(DIALOG_PAD),
                        Style::default().bg(pal.bg),
                    )];
                    spans.extend(content);
                    let used = DIALOG_PAD + content_width;
                    let bar_end = inner_width.saturating_sub(DIALOG_PAD);
                    if bar_end > used {
                        spans.push(Span::styled(
                            " ".repeat(bar_end - used),
                            Style::default().bg(fill_bg),
                        ));
                    }
                    Line::from(spans)
                }
                DialogLine::Clickable(..) => unreachable!("clickable lines aren't nested"),
            };
            let row = lines.len() as u16;
            for (span, hit) in hits {
                let (start, width) = match span {
                    Some(span) => (
                        line.spans[..=span].iter().map(Span::width).sum::<usize>(),
                        line.spans.get(span + 1).map_or(0, Span::width),
                    ),
                    None => (DIALOG_PAD, inner_width.saturating_sub(2 * DIALOG_PAD)),
                };
                hit_cells.push((row, start, width, hit));
            }
            lines.push(line);
        }
    }

    let paragraph = Paragraph::new(lines).block(block);

    draw_shadow_for(frame, outer_area);
    frame.render_widget(Clear, outer_area);
    frame.render_widget(
        Block::default().style(Style::default().bg(pal.bg)),
        outer_area,
    );
    frame.render_widget(paragraph, area);

    // Patch the border column on each divider row into a single-line-into-
    // double-border tee (`╟`/`╢`) now that the block has drawn its own `║`
    // there — content-row index `row` sits at `area.y + 1 + row` since the
    // top border consumes row 0.
    let buf = frame.buffer_mut();
    let border_style = Style::default().fg(pal.border_fg).bg(pal.bg);
    // Only rows inside the border: a divider never takes its place.
    for row in divider_rows.into_iter().filter(|&row| row + 2 < height) {
        let y = area.y + 1 + row;
        if let Some(cell) = buf.cell_mut((area.x, y)) {
            cell.set_symbol("╟").set_style(border_style);
        }
        if let Some(cell) = buf.cell_mut((area.x + width.saturating_sub(1), y)) {
            cell.set_symbol("╢").set_style(border_style);
        }
    }

    // Only what's inside the border, cut to it: a row or the end of a
    // line the screen had no room for takes no clicks.
    let inside = Rect {
        x: area.x + 1,
        y: area.y + 1,
        width: width.saturating_sub(2),
        height: height.saturating_sub(2),
    };
    hit_cells
        .into_iter()
        .map(|(row, start, cells, hit)| {
            let rect = Rect {
                x: inside.x.saturating_add(start as u16),
                y: inside.y + row,
                width: cells as u16,
                height: 1,
            };
            (rect.intersection(inside), hit)
        })
        .filter(|(rect, _)| !rect.is_empty())
        .collect()
}

/// How many lines of each section (`lens`, top to bottom) fit in `room`
/// rows, the dividers between them counted: lines go from the end of the
/// longest section between the first and the last, which are kept to the
/// end (only the last when there are two). A section left with no lines
/// takes its divider with it.
fn fit_sections(lens: &[usize], room: usize) -> Vec<usize> {
    let mut kept = lens.to_vec();
    let needed = |kept: &[usize]| {
        let lines: usize = kept.iter().sum();
        let sections = kept.iter().filter(|&&n| n > 0).count();
        lines + sections.saturating_sub(1)
    };
    let last = lens.len().saturating_sub(1);
    let protected = |idx: usize| idx == last || (idx == 0 && lens.len() >= 3);
    while needed(&kept) > room {
        // The longest unprotected section; then the first, then the last.
        let pick = (0..kept.len())
            .filter(|&idx| !protected(idx) && kept[idx] > 0)
            .max_by_key(|&idx| (kept[idx], std::cmp::Reverse(idx)))
            .or_else(|| (0..kept.len()).find(|&idx| kept[idx] > 0));
        match pick {
            Some(idx) => kept[idx] -= 1,
            None => break,
        }
    }
    kept
}

fn item_summary(items: &[(String, PathBuf)]) -> String {
    match items {
        [(name, _)] => format!("\"{name}\""),
        _ => format!("{} items", items.len()),
    }
}

/// Delete/Trash confirmation.
fn draw_confirm_dialog(
    frame: &mut Frame,
    classic_style: bool,
    kind: DialogKind,
    summary: &str,
    cancel_focused: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let verb = kind.verb();

    let message = match kind {
        DialogKind::Trash | DialogKind::TrashByCopy => format!("Move {summary} to trash?"),
        DialogKind::Delete => format!("Permanently delete {summary}?"),
        _ => format!("{verb} {summary}?"),
    };
    let mut sections = vec![vec![DialogLine::Text(Line::from(Span::styled(
        message,
        Style::default().fg(pal.fg),
    )))]];

    let mut primary = verb;
    if kind == DialogKind::TrashByCopy {
        primary = "Copy to trash";
        let warn = |line: &'static str| {
            DialogLine::Text(Line::from(Span::styled(
                line,
                Style::default().fg(pal.fg).add_modifier(Modifier::BOLD),
            )))
        };
        let note = |line: &'static str| {
            DialogLine::Text(Line::from(Span::styled(line, Style::default().fg(pal.fg))))
        };
        sections.push(vec![
            warn("WARNING: no usable trash on this drive."),
            note("Everything will be COPIED into your home trash, then"),
            note("deleted here. Big files take a while; it runs with a"),
            note("progress window you can send to the background."),
            note("(Shift+F8 deletes permanently instead.)"),
        ]);
    }

    sections.push(vec![button_row(
        &[(primary, !cancel_focused), ("Cancel", cancel_focused)],
        &pal,
    )]);

    draw_dialog_frame(frame, classic_style, verb, sections, true)
}

/// What F8's confirm in the Changes view says: its title, the line before
/// the path, the lines after it, and the button that does it.
struct ChangeConfirmText {
    title: &'static str,
    lead: &'static str,
    notes: Vec<String>,
    primary: &'static str,
}

fn change_confirm_text(confirm: &ChangeConfirm) -> ChangeConfirmText {
    let row = &confirm.row;
    let trash = confirm.delete_kind != DialogKind::Delete;
    let deleted = row.letter == 'D';
    let note = |text: &str| text.to_string();
    match confirm.action {
        RowAction::Discard if deleted => ChangeConfirmText {
            title: "Discard",
            lead: "Bring back the deleted file",
            notes: vec![note("It comes back as staged, or else as last committed.")],
            primary: "Discard",
        },
        RowAction::Discard => ChangeConfirmText {
            title: "Discard",
            lead: "Discard the changes to",
            notes: vec![
                note("It goes back as staged, or else as last committed."),
                note("The changes will be lost."),
            ],
            primary: "Discard",
        },
        RowAction::DiscardStaged => ChangeConfirmText {
            title: "Discard",
            // A staged removal of a file still on disk (`git rm --cached`):
            // the file there is replaced.
            lead: if deleted && !confirm.on_disk {
                "Bring back the deleted file"
            } else {
                "Discard all the changes to"
            },
            notes: vec![
                note("Staged and not: back as in the last commit (HEAD)."),
                note("The changes will be lost."),
            ],
            primary: "Discard",
        },
        RowAction::DropNew => {
            let mut notes = vec![note("It is not in the last commit: it leaves the index,")];
            notes.push(match (confirm.on_disk, trash) {
                (false, _) => note("and it is already gone from the disk."),
                (true, true) => note("and the file goes to the trash."),
                (true, false) => note("and the file is deleted for good."),
            });
            if row.letter == 'R'
                && let Some(orig) = &row.orig_path
            {
                notes.push(format!("{orig} comes back as last committed."));
            }
            ChangeConfirmText {
                title: if trash { "Trash" } else { "Delete" },
                lead: "Discard the new file",
                notes,
                primary: if trash { "Trash" } else { "Delete" },
            }
        }
        RowAction::DeleteUntracked => {
            let dir = row.path.ends_with('/');
            let (lead, title, primary) = match (confirm.delete_kind, dir) {
                (DialogKind::Delete, false) => {
                    ("Permanently delete the untracked file", "Delete", "Delete")
                }
                (DialogKind::Delete, true) => (
                    "Permanently delete the untracked directory",
                    "Delete",
                    "Delete",
                ),
                (DialogKind::TrashByCopy, false) => {
                    ("Move the untracked file to trash", "Trash", "Copy to trash")
                }
                (DialogKind::TrashByCopy, true) => (
                    "Move the untracked directory to trash",
                    "Trash",
                    "Copy to trash",
                ),
                (_, false) => ("Move the untracked file to trash", "Trash", "Trash"),
                (_, true) => ("Move the untracked directory to trash", "Trash", "Trash"),
            };
            let notes = if confirm.delete_kind == DialogKind::TrashByCopy {
                vec![
                    note("No usable trash on this drive: it is COPIED into"),
                    note("your home trash, then deleted here."),
                ]
            } else {
                Vec::new()
            };
            ChangeConfirmText {
                title,
                lead,
                notes,
                primary,
            }
        }
        // F2 asks only on a conflict whose file still has its markers.
        RowAction::Stage | RowAction::Unstage => ChangeConfirmText {
            title: "Stage",
            lead: "still has conflict markers.",
            notes: vec![note("Mark it as resolved?")],
            primary: "Stage",
        },
    }
}

/// F8's confirm in the Changes view: what goes, the path (its end, when it
/// doesn't fit), what's lost — in the same box and colours as F8's Delete.
/// F2's on a conflict whose file still has its markers, in the same box.
fn draw_change_confirm_dialog(
    frame: &mut Frame,
    classic_style: bool,
    confirm: &ChangeConfirm,
    cancel_focused: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let text = change_confirm_text(confirm);
    let plain = |line: String| {
        DialogLine::Text(Line::from(Span::styled(line, Style::default().fg(pal.fg))))
    };
    let bold = Style::default().fg(pal.fg).add_modifier(Modifier::BOLD);
    let width = dialog_field_width(frame.area().width);
    let mut message = if confirm.action == RowAction::Stage {
        // "<path> still has conflict markers." — the path cut to fit.
        let lead = format!(" {}", text.lead);
        let path = fit_path_title(
            &confirm.row.path,
            width.saturating_sub(lead.chars().count()),
        );
        vec![DialogLine::Text(Line::from(vec![
            Span::styled(path, bold),
            Span::styled(lead, Style::default().fg(pal.fg)),
        ]))]
    } else {
        let path = fit_path_title(&confirm.row.path, width.saturating_sub(1));
        vec![
            plain(format!("{}:", text.lead)),
            DialogLine::Text(Line::from(Span::styled(format!("{path}?"), bold))),
        ]
    };
    message.extend(text.notes.into_iter().map(plain));
    let sections = vec![
        message,
        vec![button_row(
            &[(text.primary, !cancel_focused), ("Cancel", cancel_focused)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, text.title, sections, true)
}

/// How many cells of a dialog's width a `DialogLine::Field` can use, on a
/// screen `screen_width` wide: what's left inside the outer margin, the border
/// and the padding on each side.
fn dialog_field_width(screen_width: u16) -> usize {
    (screen_width as usize).saturating_sub(2 * OUTER_PAD_X as usize + 2 + 2 * DIALOG_PAD)
}

/// Which characters of a field fit in `max_cells` with the cursor (the cell
/// at `cursor`, or one past the end) among them, as a `start..end` range.
/// Text that doesn't fit gets `…` on each clipped side, so two cells are kept
/// for those, and some of what follows the cursor stays visible.
fn visible_chars(chars: &[char], cursor: usize, max_cells: usize) -> (usize, usize) {
    let width = |c: char| Span::raw(c.to_string()).width();
    let cursor_cells = chars.get(cursor).map_or(1, |&c| width(c).max(1));
    let total: usize =
        chars.iter().map(|&c| width(c)).sum::<usize>() + usize::from(cursor >= chars.len());
    if total <= max_cells {
        return (0, chars.len());
    }
    let budget = max_cells.saturating_sub(2).max(cursor_cells);
    let mut used = cursor_cells;
    let mut start = cursor;
    let mut end = (cursor + 1).min(chars.len());
    let right_context = used + budget / 4;
    while end < chars.len() && used + width(chars[end]) <= right_context {
        used += width(chars[end]);
        end += 1;
    }
    while start > 0 && used + width(chars[start - 1]) <= budget {
        start -= 1;
        used += width(chars[start]);
    }
    while end < chars.len() && used + width(chars[end]) <= budget {
        used += width(chars[end]);
        end += 1;
    }
    (start, end)
}

/// Which of the two buttons to highlight. Left/Right move the cursor while the
/// field has the focus, so none may look selectable then.
fn focused_buttons(editing: bool, cancel_focused: bool) -> (bool, bool) {
    (!editing && !cancel_focused, !editing && cancel_focused)
}

/// A dialog's text as a highlighted field. With the focus on it the cursor is
/// a solid block; otherwise, since typing still goes there, a blinking `_` at
/// the end, or an underlined character within the text.
fn text_field_line(
    field: &TextField,
    editing: bool,
    screen_width: u16,
    pal: &DialogPalette,
) -> DialogLine<'static> {
    let style = Style::default().bg(pal.field_bg).fg(pal.field_fg);
    let chars: Vec<char> = field.text().chars().collect();
    let cursor = field.cursor();
    let (start, end) = visible_chars(&chars, cursor, dialog_field_width(screen_width));
    let slice = |from: usize, to: usize| chars[from..to].iter().collect::<String>();

    let mut content = Vec::new();
    if start > 0 {
        content.push(Span::styled("…", style));
    }
    content.push(Span::styled(slice(start, cursor), style));
    content.push(match (chars.get(cursor), editing) {
        (Some(c), true) => Span::styled(c.to_string(), style.add_modifier(Modifier::REVERSED)),
        (None, true) => Span::styled(" ", style.add_modifier(Modifier::REVERSED)),
        (Some(c), false) => Span::styled(c.to_string(), style.add_modifier(Modifier::UNDERLINED)),
        (None, false) => Span::styled("_", style.add_modifier(Modifier::SLOW_BLINK)),
    });
    if end > cursor + 1 {
        content.push(Span::styled(slice(cursor + 1, end), style));
    }
    if end < chars.len() {
        content.push(Span::styled("…", style));
    }
    let line = DialogLine::Field {
        content,
        fill_bg: pal.field_bg,
    };
    DialogLine::Clickable(Box::new(line), vec![(None, DialogHit::Field)])
}

/// Copy/Move: the question, the editable target, and the buttons — or the
/// overwrite prompt when that target has items in the way.
fn draw_transfer_dialog(
    frame: &mut Frame,
    classic_style: bool,
    transfer: &Transfer,
    cancel_focused: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let field = text_field_line(&transfer.field, transfer.editing, frame.area().width, &pal);
    let (primary_focused, cancel_focused) = focused_buttons(transfer.editing, cancel_focused);
    if let Some(overwrite) = &transfer.overwrite
        && transfer.kind == DialogKind::Extract
        && transfer.compressed.is_none()
    {
        // Extract's directory is there already: into it, or not at all.
        let text =
            |s: String| DialogLine::Text(Line::from(Span::styled(s, Style::default().fg(pal.fg))));
        let name = overwrite.conflicts.first().map_or("", String::as_str);
        let sections = vec![
            vec![text(format!(
                "\"{name}\" already exists: decompress into it, or edit the path"
            ))],
            vec![field],
            vec![text(
                "Files in it with the same names are replaced.".to_string(),
            )],
            vec![button_row(
                &[("Decompress", primary_focused), ("Cancel", cancel_focused)],
                &pal,
            )],
        ];
        return draw_dialog_frame(frame, classic_style, "Decompress", sections, true);
    }
    if let Some(overwrite) = &transfer.overwrite {
        // A compressed file's own size says nothing of what it gives.
        let comparison = match overwrite.conflicts.as_slice() {
            [_] if transfer.compressed.is_some() => None,
            [name] => overwrite
                .items
                .iter()
                .find(|(item, _)| item == name)
                .and_then(|(_, src)| {
                    entry_summary(src).zip(entry_summary(&overwrite.dest_dir.join(name)))
                }),
            _ => None,
        };
        return draw_overwrite_dialog(
            frame,
            classic_style,
            &overwrite.conflicts,
            field,
            comparison,
            button_row(
                &[("Overwrite", primary_focused), ("Cancel", cancel_focused)],
                &pal,
            ),
        );
    }
    let verb = transfer.kind.verb();
    // Extract names the archive (or compressed file), not what it gives.
    let what = match (transfer.kind, transfer.items.as_slice()) {
        (DialogKind::Extract, [(_, archive)]) => {
            archive.file_name().map_or_else(String::new, |name| {
                format!("\"{}\"", name.to_string_lossy())
            })
        }
        _ => item_summary(&transfer.items),
    };
    let message = format!("{verb} {what} to");
    let sections = vec![
        vec![DialogLine::Text(Line::from(Span::styled(
            message,
            Style::default().fg(pal.fg),
        )))],
        vec![field],
        vec![button_row(
            &[(verb, primary_focused), ("Cancel", cancel_focused)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, verb, sections, true)
}

/// `path` cut to its last `width` cells or so, with `…` where its start
/// was: the end of a path says most about where it is.
fn fit_path_start(path: &str, width: usize) -> String {
    let count = path.chars().count();
    if count <= width {
        return path.to_string();
    }
    let tail: String = path.chars().skip(count - width.saturating_sub(1)).collect();
    format!("\u{2026}{tail}")
}

/// Pack: the archive's name (editable) and where it goes, the format —
/// `(•) zip   ( ) tar.gz`, Left/Right picking one while the row
/// has the focus — and the buttons. Once the name is taken: whether to
/// replace that file.
fn draw_pack_dialog(
    frame: &mut Frame,
    classic_style: bool,
    pack: &PackDialog,
    cancel: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let text =
        |s: String| DialogLine::Text(Line::from(Span::styled(s, Style::default().fg(pal.fg))));
    let field = text_field_line(&pack.field, pack.editing, frame.area().width, &pal);
    let on_buttons = !pack.editing && !pack.on_format;
    let (primary, cancel) = (on_buttons && !cancel, on_buttons && cancel);
    let width = dialog_field_width(frame.area().width);
    let dest = pack.dest_dir.display().to_string();
    if pack.overwrite {
        let name = pack.field.text();
        let existing = entry_summary(&pack.dest_dir.join(name)).map_or_else(String::new, |e| {
            format!(
                "Existing: {}  {}",
                e.size.trim(),
                format_modified(e.modified)
            )
        });
        let sections = vec![
            vec![text(format!(
                "\"{name}\" already exists: overwrite, or edit the name"
            ))],
            vec![
                field,
                text(format!(
                    "in {}",
                    fit_path_start(&dest, width.saturating_sub(3))
                )),
            ],
            vec![text(existing)],
            vec![button_row(
                &[("Overwrite", primary), ("Cancel", cancel)],
                &pal,
            )],
        ];
        return draw_dialog_frame(frame, classic_style, "Overwrite", sections, true);
    }
    let mut formats = vec![Span::styled("Format:  ", Style::default().fg(pal.fg))];
    for (idx, format) in crate::archive::Format::PACKABLE.into_iter().enumerate() {
        if idx > 0 {
            formats.push(Span::raw("   "));
        }
        let chosen = format == pack.format;
        let mark = if chosen { '\u{2022}' } else { ' ' };
        let style = if chosen && pack.on_format && !pack.editing {
            Style::default()
                .bg(pal.button_default_bg)
                .fg(pal.button_default_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(pal.fg)
        };
        formats.push(Span::styled(format!("({mark}) {}", format.label()), style));
    }
    let sections = vec![
        vec![
            text(format!("Compress {} as", item_summary(&pack.items))),
            field,
            text(format!(
                "in {}",
                fit_path_start(&dest, width.saturating_sub(3))
            )),
        ],
        // Each `(•) name` is the span after the label, then every second.
        vec![DialogLine::Clickable(
            Box::new(DialogLine::Text(Line::from(formats))),
            (0..crate::archive::Format::PACKABLE.len())
                .map(|idx| (Some(1 + 2 * idx), DialogHit::Choice(idx)))
                .collect(),
        )],
        vec![button_row(
            &[("Compress", primary), ("Cancel", cancel)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, "Compress", sections, true)
}

/// Size and modified time of one side of an overwrite, as the listing shows
/// them.
struct EntrySummary {
    size: String,
    modified: Option<std::time::SystemTime>,
}

fn entry_summary(path: &std::path::Path) -> Option<EntrySummary> {
    let meta = std::fs::metadata(path)
        .or_else(|_| std::fs::symlink_metadata(path))
        .ok()?;
    let size = if meta.is_dir() {
        "<DIR>".to_string()
    } else {
        format_size(meta.len())
    };
    Some(EntrySummary {
        size,
        modified: meta.modified().ok(),
    })
}

/// How many conflicting names an overwrite prompt lists before summing up
/// the rest, so a big batch doesn't grow the dialog past the screen.
const OVERWRITE_LIST_LIMIT: usize = 3;

/// Copy/Move onto items that already exist: names what's in the way and,
/// for a single item, puts both versions' size and date side by side with
/// the newer one marked, so it's clear what would be replaced. The target
/// stays editable, for going elsewhere instead.
fn draw_overwrite_dialog(
    frame: &mut Frame,
    classic_style: bool,
    conflicts: &[String],
    field: DialogLine<'static>,
    comparison: Option<(EntrySummary, EntrySummary)>,
    buttons: DialogLine<'static>,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let text =
        |s: String| DialogLine::Text(Line::from(Span::styled(s, Style::default().fg(pal.fg))));

    let message = match conflicts {
        [name] => format!("\"{name}\" already exists: overwrite, or edit the path"),
        _ => format!(
            "{} items already exist: overwrite, or edit the path",
            conflicts.len()
        ),
    };
    let mut sections = vec![vec![text(message)], vec![field]];

    let details = match comparison {
        Some((new, existing)) => {
            let is_newer = |a: &EntrySummary, b: &EntrySummary| matches!((a.modified, b.modified), (Some(a), Some(b)) if a > b);
            let row = |label: &str, entry: &EntrySummary, newer: bool| {
                text(format!(
                    "{label} {:>12}  {}{}",
                    entry.size,
                    format_modified(entry.modified),
                    if newer { "  (newer)" } else { "" }
                ))
            };
            vec![
                row("New:     ", &new, is_newer(&new, &existing)),
                row("Existing:", &existing, is_newer(&existing, &new)),
            ]
        }
        None => {
            let mut lines: Vec<DialogLine> = conflicts
                .iter()
                .take(OVERWRITE_LIST_LIMIT)
                .map(|name| text(name.clone()))
                .collect();
            if conflicts.len() > OVERWRITE_LIST_LIMIT {
                lines.push(text(format!(
                    "…and {} more",
                    conflicts.len() - OVERWRITE_LIST_LIMIT
                )));
            }
            lines
        }
    };
    sections.push(details);

    sections.push(vec![buttons]);

    draw_dialog_frame(frame, classic_style, "Overwrite", sections, true)
}

fn draw_quit_dialog(
    frame: &mut Frame,
    classic_style: bool,
    job: Option<&Job>,
    cancel_focused: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let mut message = vec![DialogLine::Text(Line::from(Span::styled(
        "Quit Peter Commander?",
        Style::default().fg(pal.fg),
    )))];
    if let Some(job) = job {
        let warning = if job.kind == DialogKind::TrashByCopy {
            "A move to trash is running: it will stop after the current item.".to_string()
        } else {
            format!(
                "The {} job is still running and will be cancelled.",
                job.kind.verb().to_lowercase()
            )
        };
        message.push(DialogLine::Text(Line::from(Span::styled(
            warning,
            Style::default().fg(pal.fg).add_modifier(Modifier::BOLD),
        ))));
    }
    let sections = vec![
        message,
        vec![button_row(
            &[("Quit", !cancel_focused), ("Cancel", cancel_focused)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, "Quit", sections, false)
}

/// Saving onto a file that's there already: replace it?
fn draw_save_over_dialog(
    frame: &mut Frame,
    classic_style: bool,
    name: &str,
    cancel: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let sections = vec![
        vec![DialogLine::Text(Line::from(Span::styled(
            format!("\"{name}\" already exists. Replace it?"),
            Style::default().fg(pal.fg),
        )))],
        vec![button_row(
            &[("Replace", !cancel), ("Cancel", cancel)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, "Save As", sections, false)
}

/// Closing the editor (or quitting) with unsaved changes, as Notepad asks.
fn draw_unsaved_dialog(
    frame: &mut Frame,
    classic_style: bool,
    name: &str,
    focused: usize,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let sections = vec![
        vec![DialogLine::Text(Line::from(Span::styled(
            format!("Save changes to \"{name}\"?"),
            Style::default().fg(pal.fg),
        )))],
        vec![button_row(
            &[
                ("Save", focused == 0),
                ("Don't Save", focused == 1),
                ("Cancel", focused == 2),
            ],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, "Unsaved Changes", sections, false)
}

/// How many `old → new` lines the bulk-rename prompt shows before summing
/// up the rest.
const BULK_RENAME_LIST_LIMIT: usize = 5;

/// Rename Selected confirmation: a sample of the renames and, when some new
/// names are already taken by files outside the batch, a warning listing
/// what would be replaced — the primary button then reads "Overwrite".
fn draw_rename_selected_dialog(
    frame: &mut Frame,
    classic_style: bool,
    dir: &str,
    plan: &Plan,
    cancel_focused: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let text =
        |s: String| DialogLine::Text(Line::from(Span::styled(s, Style::default().fg(pal.fg))));
    let bold = |s: String| {
        DialogLine::Text(Line::from(Span::styled(
            s,
            Style::default().fg(pal.fg).add_modifier(Modifier::BOLD),
        )))
    };
    let summarize = |names: Vec<String>, limit: usize| {
        let total = names.len();
        let mut lines: Vec<DialogLine> = names.into_iter().take(limit).map(text).collect();
        if total > limit {
            lines.push(text(format!("…and {} more", total - limit)));
        }
        lines
    };

    let mut sections = vec![
        vec![text(format!("Rename {} item(s) in", plan.renames.len()))],
        vec![DialogLine::Field {
            content: vec![Span::styled(
                dir.to_string(),
                Style::default().bg(pal.field_bg).fg(pal.field_fg),
            )],
            fill_bg: pal.field_bg,
        }],
        summarize(
            plan.renames
                .iter()
                .map(|(old, new)| format!("{old} \u{2192} {new}"))
                .collect(),
            BULK_RENAME_LIST_LIMIT,
        ),
    ];
    if !plan.overwrites.is_empty() {
        let mut warning = vec![bold(format!(
            "WARNING: {} existing item(s) will be overwritten:",
            plan.overwrites.len()
        ))];
        warning.extend(summarize(plan.overwrites.clone(), OVERWRITE_LIST_LIMIT));
        sections.push(warning);
    }
    let primary = if plan.overwrites.is_empty() {
        "Rename"
    } else {
        "Overwrite"
    };
    sections.push(vec![button_row(
        &[(primary, !cancel_focused), ("Cancel", cancel_focused)],
        &pal,
    )]);
    draw_dialog_frame(frame, classic_style, "Rename Selected", sections, true)
}

/// Width of the progress window's bar, in cells.
const PROGRESS_BAR_WIDTH: usize = 40;

/// The Copy/Move progress window: which item, which file, a bar with the
/// percentage and byte counts, and [ Background ] [ Cancel ].
fn draw_job_dialog(frame: &mut Frame, app: &App, job: &Job) -> DialogTiles {
    let classic_style = app.classic_style;
    let cancel_focused = app.job_cancel_focused;
    let pal = dialog_palette(classic_style);
    let text =
        |s: String| DialogLine::Text(Line::from(Span::styled(s, Style::default().fg(pal.fg))));
    let progress = job.progress();
    let verb = job.kind.verb();
    let total_items = job.items.len();
    let trash = job.kind == DialogKind::TrashByCopy;

    let status = if job.is_cancelling() && trash {
        // The crate can't be stopped part-way through an item.
        let then = if app.quit_when_job_done {
            ", then quitting"
        } else {
            ""
        };
        format!("Stopping — finishing the current item first{then}…")
    } else if job.is_cancelling() {
        "Cancelling…".to_string()
    } else if progress.scanning {
        "Counting files…".to_string()
    } else if trash {
        format!(
            "Copying item {} of {total_items} into the trash at",
            progress.item.max(1)
        )
    } else if job.kind == DialogKind::Pack {
        format!("Compressing {} into", item_summary(&job.items))
    } else {
        format!(
            "{} item {} of {total_items} to",
            match job.kind {
                DialogKind::Move => "Moving",
                DialogKind::Extract => "Decompressing",
                _ => "Copying",
            },
            progress.item.max(1)
        )
    };
    let elapsed = job.started.elapsed().as_secs();
    let elapsed = format!("{}:{:02}", elapsed / 60, elapsed % 60);
    let fraction = job_fraction(&progress);
    // Floored, so it never claims 100% while anything is left.
    let filled = (fraction * PROGRESS_BAR_WIDTH as f64) as usize;
    let bar = format!(
        "{}{} {:>3}%",
        "\u{2588}".repeat(filled),
        "\u{2591}".repeat(PROGRESS_BAR_WIDTH - filled),
        (fraction * 100.0) as u32
    );

    let sections = vec![
        vec![text(status)],
        vec![DialogLine::Field {
            content: vec![Span::styled(
                // Pack's archive with its name in sight, however long the
                // path before it.
                job.reveal
                    .as_ref()
                    .filter(|_| job.kind == DialogKind::Pack)
                    .map_or_else(
                        || job.dest_dir.display().to_string(),
                        |(target, _)| {
                            fit_path_start(
                                &target.display().to_string(),
                                dialog_field_width(frame.area().width),
                            )
                        },
                    ),
                Style::default().bg(pal.field_bg).fg(pal.field_fg),
            )],
            fill_bg: pal.field_bg,
        }],
        vec![
            text(
                fit_name(&progress.current, PROGRESS_BAR_WIDTH + 5)
                    .trim_end()
                    .to_string(),
            ),
            text(bar),
            text(format!(
                "{} of {}   {} of {} files   {elapsed}",
                human_bytes(progress.bytes_done),
                human_bytes(progress.bytes_total),
                progress.files_done,
                progress.files_total
            )),
        ],
        vec![button_row(
            &[("Background", !cancel_focused), ("Cancel", cancel_focused)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, verb, sections, true)
}

/// Enter on an archive that's still being indexed: what's being read, and
/// the way out — Esc, which leaves the cursor on the archive (or F10 and
/// Ctrl+Q, on to Quit).
fn draw_archive_load_dialog(frame: &mut Frame, classic_style: bool, path: &Path) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let text =
        |s: String| DialogLine::Text(Line::from(Span::styled(s, Style::default().fg(pal.fg))));
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let sections = vec![
        vec![
            text("Reading archive…".to_string()),
            text(
                fit_name(&name, PROGRESS_BAR_WIDTH + 5)
                    .trim_end()
                    .to_string(),
            ),
        ],
        vec![button_row(&[("Cancel", true)], &pal)],
    ];
    draw_dialog_frame(frame, classic_style, "Archive", sections, false)
}

/// How far along a job is, 0.0–1.0: by bytes (an item that can't report
/// its own progress counting as half done — see `Progress::opaque_bytes`),
/// falling back to the file count when there are no bytes to speak of
/// (only empty files/symlinks),
/// and held just under 100% while any file is still left — so one big file
/// plus thousands of tiny ones doesn't claim to be done early.
fn job_fraction(progress: &crate::job::Progress) -> f64 {
    let ratio = |done: u64, total: u64| (done as f64 / total.max(1) as f64).min(1.0);
    let fraction = if progress.bytes_total > 0 {
        ratio(
            progress.bytes_done + progress.opaque_bytes / 2,
            progress.bytes_total,
        )
    } else {
        ratio(progress.files_done, progress.files_total)
    };
    if progress.files_done < progress.files_total {
        fraction.min(0.99)
    } else {
        fraction
    }
}

/// Short human-readable size for progress readouts, e.g. "1.5 GB".
/// Decimal units, as disks and file managers count them: 1 KB is 1,000
/// bytes, 1 MB 1,000,000.
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    // 999,960 B is "1.0 MB", not "1000.0 KB": a step up wherever the
    // rounded value would reach 1000.
    while (unit == 0 && value >= 1000.0 || unit > 0 && value >= 999.95) && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Rename and MkDir/New file: a label line, the editable field and a button
/// row.
fn draw_input_dialog(
    frame: &mut Frame,
    classic_style: bool,
    title: &str,
    prompt: &str,
    field: &TextField,
    editing: bool,
    cancel_focused: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let (ok_focused, cancel_focused) = focused_buttons(editing, cancel_focused);
    let sections = vec![
        vec![DialogLine::Text(Line::from(Span::styled(
            prompt.to_string(),
            Style::default().fg(pal.fg),
        )))],
        vec![text_field_line(field, editing, frame.area().width, &pal)],
        vec![button_row(
            &[("OK", ok_focused), ("Cancel", cancel_focused)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, title, sections, true)
}

/// After the git status switch's right label when git can't be run.
const SETTING_GIT_NOT_FOUND: &str = "(git not found)";

const SETTINGS_HINT: &str =
    "\u{2191}/\u{2193} move   \u{2190}/\u{2192}/Space toggle   Enter save   Esc cancel";

/// Each setting is shown as a two-way switch — "left label [ ]----[x] right
/// label" — rather than a single generic checkbox, so both what's on and
/// what's off are named in positive language instead of one hard-to-phrase
/// boolean. The left column is padded to the widest left label so the
/// switches themselves line up in a column; the selected row is a full-width
/// highlighted bar, like the fields in the other dialogs.
const SWITCH_TRACK: &str = "----";

fn draw_settings_dialog(frame: &mut Frame, app: &App, selected: usize) -> DialogTiles {
    let pal = dialog_palette(app.classic_style);
    // The preset's group sits indented under it; the switches still line
    // up in one column for every row.
    let indent = |item: &SettingItem| if item.in_info_preset_group() { 2 } else { 0 };
    let left_col_width = SettingItem::ALL
        .iter()
        .map(|item| indent(item) + item.sides()[0].0.chars().count())
        .max()
        .unwrap_or(0);

    // Git status greyed for want of git says so after its right label;
    // a switch greyed by another one (shading with no line numbers) is
    // explained by that one, just above it.
    let right_label = |item: &SettingItem| {
        let label = item.sides()[1].0;
        if *item == SettingItem::GitStatus && app.setting_disabled(*item) {
            format!("{label} {SETTING_GIT_NOT_FOUND}")
        } else {
            label.to_string()
        }
    };
    let right_col_width = SettingItem::ALL
        .iter()
        .map(|item| right_label(item).chars().count())
        .max()
        .unwrap_or(0);

    // Every row is a full-width field — highlighted for the selected one,
    // dialog-colored otherwise — so all rows measure the same and moving
    // the selection never resizes the box.
    let row = |(idx, item): (usize, &SettingItem)| {
        let [(left_label, left_value), _] = item.sides();
        let right_label = right_label(item);
        // The preset with its group mixed stands at neither side.
        let value = if *item == SettingItem::InfoPreset {
            app.info_preset()
        } else {
            Some(app.setting_value(*item))
        };
        let (left_box, right_box) = match value {
            Some(value) if value == left_value => ("[x]", "[ ]"),
            Some(_) => ("[ ]", "[x]"),
            None => ("[ ]", "[ ]"),
        };
        // Split at the middle of the track: a click on either half picks
        // that side, as Left/Right do.
        let (track_left, track_right) = SWITCH_TRACK.split_at(SWITCH_TRACK.len() / 2);
        let indent = indent(item);
        let label_width = left_col_width - indent;
        let left = format!(
            " {:indent$}{left_label:<label_width$} {left_box}{track_left}",
            ""
        );
        let right = format!("{track_right}{right_box} {right_label:<right_col_width$} ");
        let (mut style, fill_bg) = if idx == selected {
            (
                Style::default()
                    .bg(pal.field_bg)
                    .fg(pal.field_fg)
                    .add_modifier(Modifier::BOLD),
                pal.field_bg,
            )
        } else {
            (Style::default().bg(pal.bg).fg(pal.fg), pal.bg)
        };
        // Greyed out like a menu item that does nothing now.
        if app.setting_disabled(*item) {
            style = style.fg(if app.classic_style {
                classic::MENU_DISABLED_FG
            } else {
                Color::DarkGray
            });
        }
        let line = DialogLine::Field {
            content: vec![Span::styled(left, style), Span::styled(right, style)],
            fill_bg,
        };
        let side = |side| (Some(side), DialogHit::Setting { row: idx, side });
        DialogLine::Clickable(Box::new(line), vec![side(0), side(1)])
    };
    // The preset with its group above a divider, then the other settings.
    // A blank line around each where the screen has room; 80x24 takes the
    // box without them.
    let (preset, settings): (Vec<_>, Vec<_>) = SettingItem::ALL
        .iter()
        .enumerate()
        .partition(|(_, item)| **item == SettingItem::InfoPreset || item.in_info_preset_group());
    let compact_height = SettingItem::ALL.len() + 7;
    let roomy = usize::from(frame.area().height) >= compact_height + 4;
    let padded = |lines: Vec<DialogLine<'static>>| {
        if roomy {
            let mut padded = vec![DialogLine::Text(Line::from(""))];
            padded.extend(lines);
            padded.push(DialogLine::Text(Line::from("")));
            padded
        } else {
            lines
        }
    };

    let sections = vec![
        padded(preset.into_iter().map(row).collect()),
        padded(settings.into_iter().map(row).collect()),
        vec![DialogLine::Centered(Line::from(Span::styled(
            SETTINGS_HINT,
            Style::default().fg(pal.fg),
        )))],
        vec![button_row(&[("Save", true), ("Cancel", false)], &pal)],
    ];
    draw_dialog_frame(frame, app.classic_style, "Settings", sections, false)
}

fn draw_menu_bar(frame: &mut Frame, area: Rect, app: &mut App) {
    app.menu_bar_tiles.clear();
    let mut x = area.x + 1; // the leading raw space
    let mut spans = Vec::new();
    spans.push(Span::raw(" "));
    for (idx, category) in app.menu_bar().iter().enumerate() {
        let is_selected = app.menu_open && idx == app.menu_category;
        let style = match (app.classic_style, is_selected) {
            (true, true) => Style::default()
                .fg(classic::MENU_BAR_SELECTED_FG)
                .bg(classic::MENU_BAR_SELECTED_BG)
                .add_modifier(Modifier::BOLD),
            (true, false) => Style::default()
                .fg(classic::MENU_BAR_FG)
                .bg(classic::MENU_BAR_BG),
            (false, true) => Style::default()
                .fg(Color::White)
                .bg(Color::Blue)
                .add_modifier(Modifier::BOLD),
            (false, false) => Style::default().fg(Color::Black).bg(Color::Gray),
        };
        let tile_width = category.title.len() as u16 + 2;
        app.menu_bar_tiles.push((
            Rect {
                x,
                y: area.y,
                width: tile_width,
                height: 1,
            },
            idx,
        ));
        x += tile_width;
        spans.push(Span::styled(format!(" {} ", category.title), style));
    }
    let bar_bg = if app.classic_style {
        classic::MENU_BAR_BG
    } else {
        Color::Gray
    };
    let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(bar_bg));
    frame.render_widget(bar, area);

    // A job sent to the background keeps a small readout at the right end
    // of the menu bar (Command > Show Progress, or Ctrl+B, brings the window back).
    if let Some(job) = &app.job
        && !app.job_visible
    {
        let percent = (job_fraction(&job.progress()) * 100.0) as u32;
        let label = format!(" {} {percent}%  Ctrl+B ", job.kind.verb());
        let width = (label.chars().count() as u16).min(area.width);
        let style = if app.classic_style {
            Style::default()
                .fg(classic::MENU_BAR_SELECTED_FG)
                .bg(classic::MENU_BAR_SELECTED_BG)
        } else {
            Style::default().fg(Color::White).bg(Color::Blue)
        };
        frame.render_widget(
            Paragraph::new(label).style(style),
            Rect {
                x: area.x + area.width - width,
                width,
                ..area
            },
        );
    }
}

/// A drop-shadow overlay. Two earlier attempts taught what doesn't work
/// here: `Modifier::DIM` only dims a cell's foreground per the ANSI spec,
/// not its background, and most of the shadow falls on blank/background
/// cells; and named colors like `Color::DarkGray` are whatever the
/// terminal's color scheme remaps them to (some dark themes map it close
/// to black, same trap as the old hardcoded `Color::White` text bug).
///
/// Where the cell underneath is a known `Color::Rgb` (true in classic
/// mode, since every classic color is an explicit RGB constant), this
/// darkens that exact color instead of replacing it — real "see-through"
/// shadow rather than a flat gray patch. For anything else (a named/Reset
/// color, i.e. following the terminal's own theme, where the actual RGB
/// isn't knowable) it falls back to a fixed dark gray fill — reverse video
/// was tried here too, but looked inconsistent against Omarchy's dynamic
/// theming, so a flat fill is the more predictable choice for that case.
struct Shadow;

/// Multiplies each RGB channel by this factor to darken it for the shadow.
const SHADOW_DARKEN_FACTOR: f32 = 0.35;
/// Flat fallback for cells whose color isn't a known RGB to darken.
const SHADOW_FALLBACK: Color = Color::Rgb(30, 30, 30);

fn darken(color: Color) -> Color {
    let Color::Rgb(r, g, b) = color else {
        return SHADOW_FALLBACK;
    };
    Color::Rgb(
        (r as f32 * SHADOW_DARKEN_FACTOR) as u8,
        (g as f32 * SHADOW_DARKEN_FACTOR) as u8,
        (b as f32 * SHADOW_DARKEN_FACTOR) as u8,
    )
}

impl Widget for Shadow {
    fn render(self, area: Rect, buf: &mut Buffer) {
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_bg(darken(cell.bg));
                    cell.set_fg(darken(cell.fg));
                }
            }
        }
    }
}

/// Draws a `Shadow` offset from `area` — call this before clearing/drawing
/// into `area` itself, so only the shadow's bottom/right sliver ends up
/// visible once the real content is drawn on top of it. The right side is
/// offset by 2 columns rather than 1 (matching classic Norton Commander):
/// terminal cells are roughly twice as tall as they are wide, so a 1-row
/// bottom shadow needs 2 columns on the right to look proportional instead
/// of lopsided.
fn draw_shadow_for(frame: &mut Frame, area: Rect) {
    let shadow_area = Rect {
        x: area.x + 1,
        y: area.y + 1,
        width: area.width + 1,
        height: area.height,
    };
    frame.render_widget(Shadow, shadow_area);
}

fn draw_menu_dropdown(frame: &mut Frame, menu_bar_area: Rect, app: &mut App) {
    // Compute the x offset of the selected category so the dropdown appears under it.
    let mut x = menu_bar_area.x + 1;
    let menu_bar = app.menu_bar();
    for category in &menu_bar[..app.menu_category] {
        x += category.title.len() as u16 + 2;
    }

    let category = &menu_bar[app.menu_category];
    let row_text_width = category
        .items
        .iter()
        .map(|action| {
            let shortcut_width = app.menu_shortcut(*action).map_or(0, |s| s.len() + 3);
            app.menu_label(*action).chars().count() + shortcut_width
        })
        .max()
        .unwrap_or(4);
    let width = (row_text_width as u16) + 4;
    // Down to the screen's bottom edge: a menu too long for that sheds its
    // separators, then its grayed-out items, then scrolls, like a list.
    let top_y = menu_bar_area.y + 1;
    let room = frame.area().bottom().saturating_sub(top_y);
    let view = menu_view(
        category.items,
        |action| app.action_enabled(action),
        app.menu_item,
        room.saturating_sub(2) as usize,
    );
    let actions: Vec<Action> = view.iter().map(|&idx| category.items[idx]).collect();
    let height = (view.len() as u16 + 2).min(room);
    let rows = height.saturating_sub(2) as usize;
    let selected = view
        .iter()
        .position(|&idx| idx == app.menu_item)
        .unwrap_or(0);
    let first = menu_scroll(&actions, selected, app.menu_scroll, rows);
    app.menu_scroll = first;
    app.menu_view_rows = rows;
    app.menu_view = view.clone();
    let shown = first..(first + rows).min(view.len());

    let area = Rect {
        x: x.min(frame.area().width.saturating_sub(width)),
        y: top_y,
        width,
        height,
    };

    // Item rows sit 1 cell in from the block's border on every side.
    app.menu_item_tiles = shown
        .clone()
        .map(|row| {
            (
                Rect {
                    x: area.x + 1,
                    y: area.y + 1 + (row - first) as u16,
                    width: area.width.saturating_sub(2),
                    height: 1,
                },
                view[row],
            )
        })
        .collect();

    let items: Vec<ListItem> = view[shown.clone()]
        .iter()
        .map(|&idx| {
            let action = &category.items[idx];
            if *action == Action::Separator {
                return ListItem::new(Line::from(Span::styled(
                    "\u{2500}".repeat(area.width.saturating_sub(2) as usize),
                    menu_border_style(app.classic_style),
                )));
            }
            let is_selected = idx == app.menu_item;
            let enabled = app.action_enabled(*action);
            let style = match (app.classic_style, is_selected, enabled) {
                (true, true, _) => Style::default()
                    .fg(classic::MENU_SELECTED_ITEM_FG)
                    .bg(classic::MENU_SELECTED_ITEM_BG)
                    .add_modifier(Modifier::BOLD),
                (true, false, true) => Style::default()
                    .fg(classic::MENU_ITEM_FG)
                    .bg(classic::MENU_BG),
                (true, false, false) => Style::default()
                    .fg(classic::MENU_DISABLED_FG)
                    .bg(classic::MENU_BG),
                (false, true, true) => Style::default()
                    .fg(Color::White)
                    .bg(Color::Blue)
                    .add_modifier(Modifier::BOLD),
                (false, true, false) => Style::default().fg(Color::DarkGray).bg(Color::Blue),
                (false, false, true) => Style::default().fg(Color::Black).bg(Color::Gray),
                (false, false, false) => Style::default().fg(Color::DarkGray).bg(Color::Gray),
            };
            // Classic NC shows the shortcut in white regardless of the
            // (yellow/muted) label color, but only for a plain, unselected
            // row — a selected/highlighted row is one uniform reverse-video
            // color for the whole line, same as everywhere else.
            let shortcut_style = if app.classic_style && !is_selected && enabled {
                Style::default()
                    .fg(Color::Rgb(255, 255, 255))
                    .bg(classic::MENU_BG)
            } else {
                style
            };
            let label = app.menu_label(*action);
            let (label_part, shortcut_part) = match app.menu_shortcut(*action) {
                Some(shortcut) => (
                    format!(
                        "{label:<label_width$}",
                        label_width = row_text_width - shortcut.len()
                    ),
                    format!(
                        "{shortcut:>shortcut_width$}",
                        shortcut_width = shortcut.len()
                    ),
                ),
                None => (format!("{label:<row_text_width$}"), String::new()),
            };
            ListItem::new(Line::from(vec![
                Span::styled(" ", style),
                Span::styled(label_part, style),
                Span::styled(shortcut_part, shortcut_style),
                Span::styled(" ", style),
            ]))
        })
        .collect();

    let block = if app.classic_style {
        Block::default()
            .borders(Borders::ALL)
            .border_style(
                Style::default()
                    .fg(classic::MENU_BORDER_FG)
                    .add_modifier(Modifier::BOLD),
            )
            .style(
                Style::default()
                    .bg(classic::MENU_BG)
                    .fg(classic::MENU_ITEM_FG),
            )
    } else {
        Block::default()
            .borders(Borders::ALL)
            .style(Style::default().bg(Color::Gray).fg(Color::Black))
    };

    draw_shadow_for(frame, area);

    frame.render_widget(Clear, area);
    frame.render_widget(List::new(items).block(block), area);

    // Tee each separator into the dropdown's border, like the dividers in
    // the dialogs.
    let border_style = menu_border_style(app.classic_style);
    let buf = frame.buffer_mut();
    for row in shown.clone() {
        if actions[row] != Action::Separator {
            continue;
        }
        let y = area.y + 1 + (row - first) as u16;
        if let Some(cell) = buf.cell_mut((area.x, y)) {
            cell.set_symbol("\u{251c}").set_style(border_style);
        }
        if let Some(cell) = buf.cell_mut((area.x + area.width.saturating_sub(1), y)) {
            cell.set_symbol("\u{2524}").set_style(border_style);
        }
    }

    // A cut-off menu marks the border on the side there's more, near the
    // right corner, as the borders' own titles sit.
    if rows > 0 {
        let x = area.right().saturating_sub(3);
        if shown.start > 0
            && let Some(cell) = buf.cell_mut((x, area.y))
        {
            cell.set_symbol("\u{25b2}").set_style(border_style);
        }
        if shown.end < view.len()
            && let Some(cell) = buf.cell_mut((x, area.bottom() - 1))
        {
            cell.set_symbol("\u{25bc}").set_style(border_style);
        }
    }
}

/// The rows of a dropdown with `items`, by index, for `rows` rows of room:
/// all of them if they fit; else without the separators; else without the
/// grayed-out items too (the selection stays, whatever it is), and what's
/// still too long scrolls.
fn menu_view(
    items: &[Action],
    enabled: impl Fn(Action) -> bool,
    selected: usize,
    rows: usize,
) -> Vec<usize> {
    let mut view: Vec<usize> = (0..items.len()).collect();
    if view.len() > rows {
        view.retain(|&idx| items[idx] != Action::Separator || idx == selected);
    }
    if view.len() > rows {
        view.retain(|&idx| enabled(items[idx]) || idx == selected);
    }
    view
}

/// The first of `items` a dropdown `rows` items tall shows, scrolled from
/// `first` only as far as it takes to keep `selected` in sight.
fn menu_scroll(items: &[Action], selected: usize, first: usize, rows: usize) -> usize {
    let len = items.len();
    if rows == 0 || len <= rows {
        return 0;
    }
    let last_first = len - rows;
    let mut first = first.min(last_first);
    if selected < first {
        first = selected;
    } else if selected >= first + rows {
        first = selected + 1 - rows;
    }
    first.min(last_first)
}

/// The pulldown's border (and separator) colors, matching `block` in
/// `draw_menu_dropdown`.
fn menu_border_style(classic_style: bool) -> Style {
    if classic_style {
        Style::default()
            .fg(classic::MENU_BORDER_FG)
            .bg(classic::MENU_BG)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Black).bg(Color::Gray)
    }
}

/// Widths of the date ("20-09-26") and time ("15:57") halves of a
/// formatted modified time, which `format_modified` joins with one space —
/// shown as separate Date and Time columns when column headers are on.
const DATE_PART_WIDTH: usize = 8;
const TIME_PART_WIDTH: usize = 5;
/// Width the size column is right-aligned to.
const SIZE_COLUMN_WIDTH: usize = 10;
/// Above this, the size column shows megabytes instead of a raw byte count
/// — a precise byte count stops being useful reading once it's this large.
const SIZE_COLLAPSE_THRESHOLD: u64 = 100_000_000;

/// Inserts a comma every 3 digits, e.g. `1234567` -> `"1,234,567"`.
fn with_thousands_separators(n: u64) -> String {
    let digits = n.to_string();
    let bytes = digits.as_bytes();
    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, &byte) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(byte as char);
    }
    result
}

/// Formats a file size for the listing: a comma-grouped byte count below
/// `SIZE_COLLAPSE_THRESHOLD`, or a comma-grouped megabyte count (decimal,
/// as `human_bytes`: 1 MB is 1,000,000 bytes) above it —
/// an exact byte count stops being readable/useful once a file is that big.
fn format_size(bytes: u64) -> String {
    if bytes >= SIZE_COLLAPSE_THRESHOLD {
        format!("{} MB", with_thousands_separators(bytes / 1_000_000))
    } else {
        with_thousands_separators(bytes)
    }
}
/// Before a pane drops a column, the name column must keep at least this
/// much: a narrower pane hides Time, then Date, then Size — whole columns,
/// least useful first — and gives the name what they freed. 12 is the most
/// the 80-column terminal's panes (38 cells inside) still leave the name
/// with every column shown, so the default layout keeps all four.
const MIN_NAME_COLUMN_WIDTH: usize = 12;

/// A pane is wide enough for the Size, Date and Time columns to get a cell
/// of margin on each side when the name column keeps at least this much.
const WIDE_PANE_NAME_WIDTH: usize = 20;

/// Which listing columns a pane shows and how wide its name column is,
/// worked out once from the pane's content width (borders excluded) so the
/// rows, the column headers, the column lines and the status line all
/// agree. The name always shows; Size, Date and Time are dropped whole,
/// Time first, when the pane is too narrow for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Columns {
    /// The margin, in cells, before each shown Size, Date and Time value
    /// (none after them): one where the pane is wide enough for every
    /// column and a roomy name, so the values don't touch the column line
    /// on their left; none where every cell is needed.
    pad: usize,
    /// The name column's width: whatever the shown columns leave.
    name: usize,
    size: bool,
    date: bool,
    time: bool,
}

impl Columns {
    /// `shared_width` (`u16::MAX` for none) limits which columns show, as
    /// the narrower pane's width does for both; the name still takes all
    /// of `inner_width` the shown columns leave.
    fn for_width(inner_width: u16, shared_width: u16) -> Self {
        let inner = inner_width as usize;
        let fits = inner_width.min(shared_width) as usize;
        let layout = |pad, size, date, time| Columns {
            pad,
            name: 0,
            size,
            date,
            time,
        };
        // Widest first: every column with margins, then without, then
        // fewer columns, until the name keeps its minimum.
        let candidates = [
            (layout(1, true, true, true), WIDE_PANE_NAME_WIDTH),
            (layout(0, true, true, true), MIN_NAME_COLUMN_WIDTH),
            (layout(0, true, true, false), MIN_NAME_COLUMN_WIDTH),
            (layout(0, true, false, false), MIN_NAME_COLUMN_WIDTH),
        ];
        let columns = candidates
            .into_iter()
            .find(|(columns, min_name)| fits >= columns.fixed_width() + min_name)
            .map_or(layout(0, false, false, false), |(columns, _)| columns);
        Columns {
            name: inner.saturating_sub(columns.fixed_width()),
            ..columns
        }
    }

    /// The shown Size, Date and Time columns, in order, with their widths.
    fn extra(self) -> impl Iterator<Item = (usize, usize)> {
        [
            (self.size, SIZE_COLUMN_WIDTH),
            (self.date, DATE_PART_WIDTH),
            (self.time, TIME_PART_WIDTH),
        ]
        .into_iter()
        .enumerate()
        .filter(|&(_, (shown, _))| shown)
        .map(|(idx, (_, width))| (idx + 1, width))
    }

    /// Everything but the name: each shown column, plus the column line
    /// (a space in the row) and the margin before it.
    fn fixed_width(self) -> usize {
        self.extra().map(|(_, width)| 1 + self.pad + width).sum()
    }

    /// Where the column lines go, counted from the content's left edge:
    /// one just before each shown Size, Date and Time column.
    fn lines(self) -> Vec<usize> {
        let mut x = self.name;
        self.extra()
            .map(|(_, width)| {
                let line = x;
                x += 1 + self.pad + width;
                line
            })
            .collect()
    }

    /// Where each header goes, counted from the content's left edge: the
    /// column (0 Name, 1 Size, 2 Date, 3 Time), its first cell and width.
    fn header_cells(self) -> Vec<(usize, usize, usize)> {
        let mut x = self.name;
        std::iter::once((0, 0, self.name))
            .chain(self.extra().map(|(idx, width)| {
                let start = x + 1 + self.pad;
                x = start + width;
                (idx, start, width)
            }))
            .collect()
    }

    /// One listing row's cells: the fitted name, then the shown columns —
    /// the size right-aligned, the date and time (from `format_modified`,
    /// or empty) — each with `pad` cells of margin before it.
    fn cells(self, name: &str, size: &str, modified: &str) -> String {
        let (date, time) = modified.split_once(' ').unwrap_or(("", ""));
        let p = " ".repeat(self.pad);
        let mut row = name.to_string();
        if self.size {
            row.push_str(&format!(" {p}{size:>SIZE_COLUMN_WIDTH$}"));
        }
        if self.date {
            row.push_str(&format!(" {p}{date:<DATE_PART_WIDTH$}"));
        }
        if self.time {
            row.push_str(&format!(" {p}{time:<TIME_PART_WIDTH$}"));
        }
        row
    }
}

/// Truncates a name to fit the name column, appending an ellipsis, instead
/// of letting a long name spill into the size/date columns.
fn fit_name(name: &str, width: usize) -> String {
    let char_count = name.chars().count();
    if char_count <= width {
        format!("{name:<width$}")
    } else {
        let truncated: String = name.chars().take(width.saturating_sub(1)).collect();
        format!("{truncated}\u{2026}")
    }
}

/// The command line's prompt: the directory commands run in, as just its
/// own name on a screen 48 columns wide or less, so there's room to type.
fn command_prompt(cwd: &Path, width: u16) -> String {
    let shown = match cwd.file_name() {
        Some(name) if width <= 48 => name.to_string_lossy(),
        _ => cwd.to_string_lossy(),
    };
    format!("{shown}> ")
}

fn draw_command_line(frame: &mut Frame, area: Rect, app: &App) {
    let cwd = match app.active {
        Side::Left => app.left.real_dir(),
        Side::Right => app.right.real_dir(),
    };
    // Once the row's background is forced to black below, the typed text
    // can't be left as Color::Reset (the terminal's own default foreground)
    // — on a light terminal theme that default is a dark color, which
    // would go invisible on a now-black background. Same lesson as the
    // earlier white-on-white pane text bug.
    // 0xAFA8AF sampled from the reference screenshot's prompt text — the
    // classic DOS "light gray" (palette color 7), not pure white.
    let typed_text_fg = if app.classic_style {
        Color::Rgb(0xAF, 0xA8, 0xAF)
    } else {
        Color::Reset
    };
    // Indented 1 column, matching the F-key bar below it — as a real
    // painted leading space rather than shrinking the render area, so
    // that column gets the row's own background instead of leaving it
    // untouched (showing whatever was underneath, e.g. the terminal's own
    // background peeking through as a stray-colored notch).
    let indent_style = if app.classic_style {
        Style::default().bg(classic::PROMPT_BG)
    } else {
        Style::default()
    };
    // The reference screenshot doesn't highlight the cwd at all — the
    // whole prompt is one uniform gray. Named `Color::Green` is also
    // exactly the kind of color a dynamically-themed terminal (e.g.
    // Omarchy) can remap to something else entirely — it showed up as
    // yellow, not green, the same lesson as every other named-color bug
    // this session.
    let cwd_fg = if app.classic_style {
        typed_text_fg
    } else {
        Color::Green
    };
    let mut spans = Vec::new();
    // The 1-column indent looks right against the terminal's own
    // background, but looks off-balance once the row has its own solid
    // blue/black backgrounds (classic mode) — skip it there.
    if !app.classic_style {
        spans.push(Span::styled(" ", indent_style));
    }
    if let Some(query) = &app.quick_search {
        spans.push(Span::styled(
            "Quick search: ",
            Style::default().fg(cwd_fg).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            query.as_str(),
            Style::default().fg(typed_text_fg),
        ));
        spans.push(Span::styled(
            "_",
            Style::default()
                .fg(typed_text_fg)
                .add_modifier(Modifier::SLOW_BLINK),
        ));
        spans.push(Span::styled(
            "   (\u{2191}/\u{2193} next match, Esc/Enter done)",
            Style::default().fg(Color::DarkGray),
        ));
    } else {
        spans.push(Span::styled(
            command_prompt(cwd, area.width),
            Style::default().fg(cwd_fg).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            &app.command_line,
            Style::default().fg(typed_text_fg),
        ));
    }
    let line = Line::from(spans);
    let paragraph = if app.classic_style {
        Paragraph::new(line).style(Style::default().bg(classic::PROMPT_BG))
    } else {
        Paragraph::new(line)
    };
    frame.render_widget(paragraph, area);
}

fn format_modified(modified: Option<std::time::SystemTime>) -> String {
    match modified {
        Some(time) => DateTime::<Local>::from(time)
            .format("%d-%m-%y %H:%M")
            .to_string(),
        None => String::new(),
    }
}

/// Fixed colors for the "Classic retro Norton Commander" setting — real
/// RGB rather than named ANSI colors, so a dynamically-themed terminal
/// (e.g. Omarchy's per-wallpaper palette) can't remap them away from the
/// intended look, the same lesson learned from the menu shadow.
mod classic {
    use ratatui::style::Color;

    pub const BG: Color = Color::Rgb(0, 0, 170);
    pub const DIR_FG: Color = Color::Rgb(255, 255, 255);
    // 0x50FFFF from the reference screenshot — a light turquoise, used for
    // both plain file text and the active pane's border.
    pub const FILE_FG: Color = Color::Rgb(0x50, 0xFF, 0xFF);
    pub const ACTIVE_BORDER_FG: Color = FILE_FG;
    pub const INACTIVE_BORDER_FG: Color = Color::Rgb(0, 170, 170);
    /// Git-ignored entries: the inactive border's darker turquoise, a step
    /// back from the file text.
    pub const GIT_IGNORED_FG: Color = INACTIVE_BORDER_FG;
    /// A diff on the blue: DOS's light green and a softened light red,
    /// readable without shouting; hunk headers in the darker cyan of the
    /// inactive border, a step back from the turquoise text, and notes in
    /// the F-key numbers' grey.
    pub const DIFF_ADDED_FG: Color = Color::Rgb(0x55, 0xFF, 0x55);
    pub const DIFF_REMOVED_FG: Color = Color::Rgb(0xFF, 0x87, 0x87);
    pub const DIFF_HUNK_FG: Color = INACTIVE_BORDER_FG;
    pub const DIFF_NOTE_FG: Color = FN_KEY_NUM_FG;
    /// The readable diff's added and removed lines: DOS's own green and red
    /// behind white text.
    pub const DIFF_ADDED_BG: Color = Color::Rgb(0, 170, 0);
    pub const DIFF_REMOVED_BG: Color = Color::Rgb(170, 0, 0);
    pub const DIFF_BG_TEXT_FG: Color = Color::Rgb(255, 255, 255);
    /// Line numbers beside the text: the F-key numbers' light grey, a
    /// step back from the turquoise text yet clearly readable on the blue;
    /// the thin line after them in the inactive border's darker cyan.
    pub const LINE_NUMBER_FG: Color = FN_KEY_NUM_FG;
    pub const LINE_NUMBER_LINE_FG: Color = INACTIVE_BORDER_FG;
    /// The editor's cursor line: its number in white, and a band of a
    /// slightly lighter blue behind its text.
    pub const CURRENT_LINE_NUMBER_FG: Color = DIR_FG;
    pub const CURRENT_LINE_BG: Color = Color::Rgb(0x10, 0x10, 0xD0);
    /// The shaded line numbers' column: a deeper blue than the panel's.
    pub const GUTTER_BG: Color = Color::Rgb(0, 0, 0x80);
    /// Syntax colours on the blue, beside the turquoise of plain text:
    /// DOS's yellow, light green and white, a light magenta that reads on
    /// blue, and comments in the F-key numbers' grey, a step back.
    pub const SYNTAX_KEYWORD_FG: Color = Color::Rgb(0xFF, 0xFF, 0x55);
    pub const SYNTAX_STRING_FG: Color = Color::Rgb(0x55, 0xFF, 0x55);
    pub const SYNTAX_CONSTANT_FG: Color = Color::Rgb(0xFF, 0x87, 0xFF);
    pub const SYNTAX_COMMENT_FG: Color = FN_KEY_NUM_FG;
    pub const SYNTAX_TYPE_FG: Color = Color::Rgb(0xFF, 0xFF, 0xFF);
    pub const SYNTAX_FUNCTION_FG: Color = Color::Rgb(0xFF, 0xFF, 0xFF);
    pub const HIGHLIGHT_BG: Color = Color::Rgb(0, 170, 170);
    pub const HIGHLIGHT_FG: Color = Color::Rgb(0, 0, 0);

    // Menu bar and dropdown — same turquoise background as the dropdown,
    // not black, with mostly-white text (a single accelerator letter is
    // yellow in the reference screenshot; not implemented yet).
    pub const MENU_BG: Color = Color::Rgb(0, 170, 170);
    pub const MENU_BAR_BG: Color = MENU_BG;
    pub const MENU_BAR_FG: Color = Color::Rgb(255, 255, 255);
    pub const MENU_BAR_SELECTED_BG: Color = Color::Rgb(255, 255, 255);
    pub const MENU_BAR_SELECTED_FG: Color = Color::Rgb(0, 0, 0);
    pub const MENU_ITEM_FG: Color = Color::Rgb(255, 255, 255);
    pub const MENU_DISABLED_FG: Color = Color::Rgb(0, 85, 85);
    pub const MENU_SELECTED_ITEM_BG: Color = Color::Rgb(0, 0, 0);
    pub const MENU_SELECTED_ITEM_FG: Color = Color::Rgb(255, 255, 255);
    pub const MENU_BORDER_FG: Color = Color::Rgb(255, 255, 255);

    // F-key bar.
    // Sampled from the reference: the F-key number is the same light gray
    // as the prompt text, not yellow.
    pub const FN_KEY_NUM_FG: Color = Color::Rgb(0xAF, 0xA8, 0xAF);
    pub const FN_KEY_NUM_BG: Color = Color::Rgb(0, 0, 0);
    pub const FN_KEY_LABEL_FG: Color = Color::Rgb(0, 0, 0);
    pub const FN_KEY_LABEL_BG: Color = Color::Rgb(0, 170, 170);

    // The command-line and status rows sit on plain black, not the pane's
    // blue — matching the original, where only the two panels are blue.
    pub const PROMPT_BG: Color = Color::Rgb(0, 0, 0);

    // Big double-bordered dialogs (Copy/Move/Delete, Rename, MkDir/New
    // file, Quit) — the classic DOS gray dialog box, not the panels' blue.
    pub const DIALOG_BG: Color = Color::Rgb(0xAF, 0xA8, 0xAF);
    pub const DIALOG_FG: Color = Color::Rgb(0, 0, 0);
    pub const DIALOG_BORDER_FG: Color = Color::Rgb(0, 0, 0);
}

/// Insert-tagged entries render in this color in both themes, so marking
/// stays visible regardless of the active palette — including on the
/// cursor row itself, where it overrides the highlight's own fg.
const MARKED_FG: Color = Color::Rgb(0xFF, 0xFF, 0x50);

/// The pane's sort indicator ("[Size↓]") — the same fixed bright yellow,
/// so it stands out from the border in either palette.
const SORT_INDICATOR_FG: Color = MARKED_FG;

/// How file panes look: the user's display settings that both panes share,
/// read from `App` once per frame.
#[derive(Clone, Copy)]
struct PaneLook {
    classic_style: bool,
    /// The file/dir count (or marked-files summary) on the bottom border.
    show_totals: bool,
    /// The Name/Size/Date/Time column headers.
    show_headers: bool,
    /// Git markers, branch and change counts, in a work tree.
    show_git: bool,
    /// The narrower pane's content width: both panes show the columns
    /// that fit there, so they don't go out of step when the screen's
    /// width is odd.
    columns_width: u16,
}

impl PaneLook {
    fn of(app: &App) -> Self {
        Self {
            classic_style: app.classic_style,
            show_totals: app.pane_totals,
            show_headers: app.column_headers,
            show_git: app.show_git(),
            columns_width: u16::MAX,
        }
    }
}

/// What a pane's bottom status row is showing.
#[derive(Clone, Copy)]
enum StatusKind {
    /// The marked files' total size.
    Marked,
    /// The repo's change counts.
    Git,
    /// The cursor's entry.
    Entry,
    /// The listing's file and dir counts, on `..`.
    Totals,
}

/// The cells the git marker takes at the end of the name column: a space
/// after the name, then the letter.
const GIT_MARKER_WIDTH: usize = 2;

/// A git marker's color: muted, from the pane's own palette, with nothing
/// that reads as an alarm — not even for a conflict.
fn git_marker_fg(kind: git::Kind, classic_style: bool) -> Color {
    use git::Kind;
    if classic_style {
        match kind {
            Kind::Conflict | Kind::Modified | Kind::Deleted => classic::DIR_FG,
            Kind::Added | Kind::Renamed => classic::FN_KEY_NUM_FG,
            Kind::Untracked => classic::GIT_IGNORED_FG,
        }
    } else {
        match kind {
            Kind::Conflict => Color::Magenta,
            Kind::Modified | Kind::Deleted => Color::Yellow,
            Kind::Added | Kind::Renamed => Color::Green,
            Kind::Untracked => Color::DarkGray,
        }
    }
}

/// Draws a pane's listing (or its Changes view) and says where its rows
/// and column headers went, for clicks.
fn draw_pane(
    frame: &mut Frame,
    area: Rect,
    pane: &Pane,
    is_active: bool,
    list_state: &mut ListState,
    look: PaneLook,
) -> PaneHits {
    if let Some(changes) = &pane.changes {
        return draw_changes_pane(frame, area, pane, changes, is_active, look);
    }
    let PaneLook {
        classic_style,
        show_totals,
        show_headers,
        show_git,
        columns_width,
    } = look;
    // `App::poll_git` keeps no status with the setting off (but for the
    // Changes view's own, not drawn here) or inside an archive; checked
    // here too so either takes effect in the same frame.
    let git = pane
        .git
        .view
        .as_ref()
        .filter(|_| show_git && !pane.in_archive());
    let marks = git.and(pane.git.marks(pane.real_dir()));
    let border_style = pane_border_style(is_active, classic_style);

    // The title is just the pane's own directory — it used to fold in the
    // selected entry's name too, which meant it changed on every Up/Down
    // press. That per-selection detail now lives in the status footer
    // below instead, where it belongs with the rest of the file info.
    // A path too long for the border keeps its end (`…/src/ui`): where
    // the pane is matters more than where that is, and inside an archive
    // the end is what says so. The preview's title does the same.
    let title = {
        let sort_width = if show_headers {
            0
        } else {
            pane.sort_indicator().chars().count() + 3
        };
        let width = usize::from(area.width.saturating_sub(2)).saturating_sub(sort_width);
        fit_path_title(&pane.shown_path().to_string_lossy(), width)
    };

    // -2 for the pane's own left/right border.
    let columns = Columns::for_width(area.width.saturating_sub(2), columns_width);
    let name_width = columns.name;
    // In a work tree the name column ends in a space and the git marker,
    // kept while the pane moves between directories so the layout doesn't
    // jump each time; outside one, it's all name.
    let name_text_width = if git.is_some() {
        name_width.saturating_sub(GIT_MARKER_WIDTH)
    } else {
        name_width
    };

    let items: Vec<ListItem> = pane
        .entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            let is_marked = pane.marked.contains(&entry.name);
            let ignored = marks.is_some_and(|m| m.is_ignored(&entry.name));
            let fg = if is_marked {
                MARKED_FG
            } else if ignored {
                if classic_style {
                    classic::GIT_IGNORED_FG
                } else {
                    Color::DarkGray
                }
            } else if entry.is_dir {
                if classic_style {
                    classic::DIR_FG
                } else {
                    Color::Cyan
                }
            } else if entry.is_executable {
                // Classic mode treats executables exactly like directories
                // (same white, bold) rather than a distinct green — the
                // size/date columns already tell them apart.
                if classic_style {
                    classic::DIR_FG
                } else {
                    Color::Green
                }
            } else if classic_style {
                classic::FILE_FG
            } else {
                // Not White: this renders straight onto the terminal's own
                // background with no contrasting box behind it, so it must
                // follow the terminal's default foreground instead of
                // assuming a dark theme (a hardcoded white was invisible on
                // light-background terminals).
                Color::Reset
            };
            let bold = is_marked || entry.is_dir || entry.is_executable;

            // The cursor row's highlight is baked in per-item (instead of
            // going through `List::highlight_style`, which would apply one
            // fixed fg to every row) so a marked entry keeps its yellow text
            // instead of being swallowed by the highlight's own fg when
            // it's also under the cursor.
            let is_cursor = is_active && idx == pane.selected;
            let style = if is_cursor {
                let bg = if classic_style {
                    classic::HIGHLIGHT_BG
                } else {
                    Color::Blue
                };
                let cursor_fg = if is_marked {
                    fg
                } else if classic_style {
                    classic::HIGHLIGHT_FG
                } else {
                    Color::White
                };
                Style::default()
                    .bg(bg)
                    .fg(cursor_fg)
                    .add_modifier(Modifier::BOLD)
            } else {
                let mut style = Style::default().fg(fg);
                if bold {
                    style = style.add_modifier(Modifier::BOLD);
                }
                style
            };

            let date = format_modified(entry.modified);
            let size_label = if entry.name == ".." {
                String::new()
            } else if entry.is_dir {
                "<DIR>".to_string()
            } else {
                format_size(entry.size)
            };
            let name = fit_name(&entry.name, name_text_width);
            // Padded even when empty (".." has no date), so every row — and
            // the cursor bar on it — spans the full width.
            if git.is_none() {
                let label = columns.cells(&name, &size_label, &date);
                return ListItem::new(Line::from(Span::styled(label, style)));
            }
            let kind = marks.and_then(|m| m.kind_of(&entry.name));
            // The cursor bar and a marked entry look as they always do,
            // marker included; elsewhere it gets its own muted color.
            let marker_style = match kind {
                Some(kind) if !is_cursor && !is_marked => {
                    Style::default().fg(git_marker_fg(kind, classic_style))
                }
                _ => style,
            };
            let marker = kind.map_or(' ', git::Kind::marker);
            ListItem::new(Line::from(vec![
                Span::styled(format!("{name} "), style),
                Span::styled(marker.to_string(), marker_style),
                Span::styled(columns.cells("", &size_label, &date), style),
            ]))
        })
        .collect();

    let mut block = Block::default()
        .title(title.clone())
        .borders(Borders::ALL)
        .border_style(border_style);
    // With column headers the sort arrow sits on its column's header;
    // without, on the border — right-aligned so a long path can't push it
    // out of sight.
    if !show_headers {
        block = block.title_top(
            Line::from(vec![
                Span::styled("[", border_style),
                Span::styled(
                    pane.sort_indicator(),
                    Style::default()
                        .fg(SORT_INDICATOR_FG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("]", border_style),
            ])
            .right_aligned(),
        );
    }
    if classic_style {
        block = block.style(Style::default().bg(classic::BG));
    }

    // The marked files, else the repo's changes (in a work tree: what
    // there is to commit matters more than the entry under the cursor),
    // else the cursor's entry.
    let status_kind = if pane.marked_summary().is_some() {
        StatusKind::Marked
    } else if git.is_some() || (show_git && pane.git.awaiting_repo()) {
        // Waiting on git for what looks like a repo: blank, not the
        // totals flashing up before the branch replaces them.
        StatusKind::Git
    } else if pane
        .selected_entry()
        .is_some_and(|entry| entry.name != "..")
    {
        StatusKind::Entry
    } else {
        StatusKind::Totals
    };
    let status_text = show_totals.then(|| match pane.marked_summary() {
        Some((count, bytes)) => format!(
            "{} bytes in {count} selected file{}",
            with_thousands_separators(bytes),
            if count == 1 { "" } else { "s" }
        ),
        // The branch and the repo's change counts, fitted to the row.
        None if matches!(status_kind, StatusKind::Git) => git
            .map(|git| {
                git.status
                    .status_line(area.width.saturating_sub(2) as usize)
            })
            .unwrap_or_default(),
        // Nothing marked: show the cursor's entry — name, size, date —
        // instead, now that the title above no longer does. Falls back to
        // plain totals for "..", which has none of those to show.
        // Lined up under the listing's own Name/Size/Date columns (same
        // widths as each row above), instead of just running the three
        // together against the left edge.
        None => match pane.selected_entry() {
            Some(entry) if entry.name != ".." => {
                let size = if entry.is_dir {
                    "<DIR>".to_string()
                } else {
                    format_size(entry.size)
                };
                let date = format_modified(entry.modified);
                let name = fit_name(&entry.name, name_width);
                columns.cells(&name, &size, &date)
            }
            _ => {
                let (files, dirs) = pane.totals();
                format!("{files} files, {dirs} dirs")
            }
        },
    });

    // A real last row (plus a divider above it) inside the border, instead
    // of the old `title_bottom` approach that wrote the status straight
    // onto the border line itself — that crowded the last listed entry
    // right up against it, unlike the top, where the ".." entry already
    // gives the path title some breathing room below it.
    let mut inner = block.inner(area);
    let header_area = (show_headers && inner.height >= 1).then(|| {
        let header = Rect { height: 1, ..inner };
        inner.y += 1;
        inner.height -= 1;
        header
    });
    let footer_rows = if inner.height >= 2 { 2 } else { 0 };
    let (list_area, show_footer) = match &status_text {
        Some(_) if footer_rows > 0 => (
            Rect {
                height: inner.height - footer_rows,
                ..inner
            },
            true,
        ),
        _ => (inner, false),
    };

    frame.render_widget(block, area);
    if let Some(header_area) = header_area {
        frame.render_widget(
            Paragraph::new(column_header_line(pane, columns)),
            header_area,
        );
    }

    // The cursor row's highlight is already baked into its `ListItem`
    // style above (so a marked entry can keep its own fg there), so `List`
    // itself doesn't need a `highlight_style` patched on top.
    let list = List::new(items);

    // Always keep the selection tracked (not just while active) so the
    // persisted `list_state`'s scroll offset stays correct for this pane
    // even while the other pane has focus; the `is_active` check above is
    // what actually hides the highlight when inactive.
    list_state.select(Some(pane.selected));
    // `List` only scrolls to keep the selection in view, so a listing that
    // got shorter (a deleted file) or a taller window would leave blank rows
    // under the last entry while others sit scrolled off the top.
    let max_offset = list.len().saturating_sub(list_area.height as usize);
    *list_state.offset_mut() = list_state.offset().min(max_offset);

    let count = list.len();
    frame.render_stateful_widget(list, list_area, list_state);
    // Read after drawing: `List` scrolls to keep the cursor in sight.
    let first = list_state.offset();
    let targets = (first..first + usize::from(list_area.height))
        .map(|idx| (idx < count).then_some(idx))
        .collect();
    let headers = header_area.map_or_else(Vec::new, |header| {
        columns
            .header_cells()
            .into_iter()
            .map(|(idx, start, width)| {
                let rect = Rect {
                    x: header.x + start as u16,
                    width: width as u16,
                    ..header
                };
                let key = match idx {
                    0 => SortKey::Name,
                    1 => SortKey::Size,
                    _ => SortKey::Modified,
                };
                (rect.intersection(header), key)
            })
            .collect()
    });

    if show_footer {
        let status_style = match status_kind {
            StatusKind::Marked => Style::default().fg(MARKED_FG).add_modifier(Modifier::BOLD),
            // Plain text, as the quick view's summary: the repo's state is
            // worth a look, not an alarm.
            StatusKind::Git | StatusKind::Totals if classic_style => {
                Style::default().fg(classic::FILE_FG)
            }
            StatusKind::Git | StatusKind::Totals => Style::default().fg(Color::Reset),
            StatusKind::Entry => border_style,
        };
        // Centered for the marked-files summary, the repo's changes and the
        // totals (standalone sentences); the per-entry line stays
        // left-aligned so it lines up with the listing's own Name/Size/Date
        // columns above it.
        let status_paragraph = Paragraph::new(status_text.unwrap_or_default())
            .style(status_style)
            .alignment(match status_kind {
                StatusKind::Marked | StatusKind::Git | StatusKind::Totals => Alignment::Center,
                StatusKind::Entry => Alignment::Left,
            });
        draw_pane_footer(frame, area, list_area, status_paragraph, border_style);
    }

    if show_headers {
        draw_column_separators(frame, area, list_area, header_area, columns, border_style);
    }
    PaneHits {
        rows: list_area,
        targets,
        headers,
        title: title_rect(area, &title),
    }
}

/// A pane's border: bright while it's the active one.
fn pane_border_style(is_active: bool, classic_style: bool) -> Style {
    if classic_style {
        let fg = if is_active {
            classic::ACTIVE_BORDER_FG
        } else {
            classic::INACTIVE_BORDER_FG
        };
        Style::default().fg(fg).add_modifier(Modifier::BOLD)
    } else if is_active {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

/// The pane's status row under the list (`list_area`), with a divider above
/// it teed into the pane's border, as the dialogs' section separators are.
fn draw_pane_footer(
    frame: &mut Frame,
    area: Rect,
    list_area: Rect,
    status: Paragraph,
    border_style: Style,
) {
    let divider_y = list_area.y + list_area.height;
    let row = |y| Rect {
        x: list_area.x,
        y,
        width: list_area.width,
        height: 1,
    };
    frame.render_widget(
        Paragraph::new("─".repeat(list_area.width as usize)).style(border_style),
        row(divider_y),
    );
    frame.render_widget(status, row(divider_y + 1));
    let buf = frame.buffer_mut();
    if let Some(cell) = buf.cell_mut((area.x, divider_y)) {
        cell.set_symbol("├").set_style(border_style);
    }
    if let Some(cell) = buf.cell_mut((area.x + area.width.saturating_sub(1), divider_y)) {
        cell.set_symbol("┤").set_style(border_style);
    }
}

/// A Changes view row's path (or a commit's file's), as pieces of text and
/// whether each is dimmed: the directory part is, the file's name isn't; a
/// rename is `old → new`.
fn change_row_pieces(orig_path: Option<&str>, path: &str) -> Vec<(String, bool)> {
    let mut pieces = Vec::new();
    if let Some(orig) = orig_path {
        pieces.push((format!("{orig} \u{2192} "), true));
    }
    // A whole directory (`newdir/`) is a name of its own.
    let bare = path.strip_suffix('/').unwrap_or(path);
    match bare.rfind('/') {
        Some(idx) => {
            pieces.push((path[..=idx].to_string(), true));
            pieces.push((path[idx + 1..].to_string(), false));
        }
        None => pieces.push((path.to_string(), false)),
    }
    pieces
}

/// `pieces` cut to `width` cells from the right, `…` last when anything
/// went: a commit's subject keeps its start.
fn fit_pieces_head(pieces: Vec<(String, bool)>, width: usize) -> Vec<(String, bool)> {
    let total: usize = pieces.iter().map(|(text, _)| text.width()).sum();
    if total <= width {
        return pieces;
    }
    let mut room = width.saturating_sub(1);
    let mut kept = Vec::new();
    for (text, dim) in pieces {
        if room == 0 {
            break;
        }
        let mut head = String::new();
        for c in text.chars() {
            let w = c.width().unwrap_or(0);
            if w > room {
                room = 0;
                break;
            }
            room -= w;
            head.push(c);
        }
        kept.push((head, dim));
    }
    let last_dim = kept.last().is_some_and(|(_, dim)| *dim);
    if width > 0 {
        kept.push(("\u{2026}".to_string(), last_dim));
    }
    kept
}

/// `pieces` cut to `width` cells from the left, `…` first when anything
/// went: the file's name is what stays in sight.
fn fit_pieces_tail(pieces: Vec<(String, bool)>, width: usize) -> Vec<(String, bool)> {
    let total: usize = pieces.iter().map(|(text, _)| text.width()).sum();
    if total <= width {
        return pieces;
    }
    let mut room = width.saturating_sub(1);
    let mut kept = Vec::new();
    for (text, dim) in pieces.into_iter().rev() {
        if room == 0 {
            break;
        }
        let mut tail = String::new();
        for c in text.chars().rev() {
            let w = c.width().unwrap_or(0);
            if w > room {
                room = 0;
                break;
            }
            room -= w;
            tail.insert(0, c);
        }
        kept.insert(0, (tail, dim));
    }
    let first_dim = kept.first().is_some_and(|(_, dim)| *dim);
    if width > 0 {
        kept.insert(0, ("\u{2026}".to_string(), first_dim));
    }
    kept
}

/// Ctrl+G's Changes view in place of the pane's listing: the repo's name
/// and branch as its title, then the Staged, Changes and Untracked groups,
/// each under a header with its count, a row a path with its status
/// letter. The status row is the branch line, as in the listing.
fn draw_changes_pane(
    frame: &mut Frame,
    area: Rect,
    pane: &Pane,
    changes: &crate::pane::ChangesView,
    is_active: bool,
    look: PaneLook,
) -> PaneHits {
    use crate::git_diff::Group;
    let classic_style = look.classic_style;
    let border_style = pane_border_style(is_active, classic_style);
    let status = pane.git.view.as_ref().map(|view| &view.status);
    let label = "[Git Changes]";
    let inside = usize::from(area.width.saturating_sub(2));
    let title = status
        .map(|status| {
            let name = status.root.file_name().map_or_else(
                || status.root.to_string_lossy(),
                |name| name.to_string_lossy(),
            );
            match status.branch_label(true) {
                Some(branch) => format!("{name} ({branch})"),
                None => name.into_owned(),
            }
        })
        .unwrap_or_default();
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style);
    let shown_title;
    if inside >= label.len() + 1 + MIN_TITLE_PATH {
        shown_title = fit_path_title(&title, inside - label.len() - 1);
        block = block.title(shown_title.clone()).title_top(
            Line::from(Span::styled(
                label,
                Style::default()
                    .fg(SORT_INDICATOR_FG)
                    .add_modifier(Modifier::BOLD),
            ))
            .right_aligned(),
        );
    } else {
        shown_title = fit_path_title(&title, inside);
        block = block.title(shown_title.clone());
    }
    if classic_style {
        block = block.style(Style::default().bg(classic::BG));
    }
    let inner = block.inner(area);
    let show_footer = look.show_totals && inner.height >= 3;
    let list_area = Rect {
        height: inner.height - if show_footer { 2 } else { 0 },
        ..inner
    };
    frame.render_widget(block, area);

    let file_fg = if classic_style {
        classic::FILE_FG
    } else {
        Color::Reset
    };
    let dim_fg = if classic_style {
        classic::GIT_IGNORED_FG
    } else {
        Color::DarkGray
    };
    let width = usize::from(inner.width);
    let header_style = Style::default()
        .fg(SORT_INDICATOR_FG)
        .add_modifier(Modifier::BOLD);
    let cursor_style = if classic_style {
        Style::default()
            .bg(classic::HIGHLIGHT_BG)
            .fg(classic::HIGHLIGHT_FG)
    } else {
        Style::default().bg(Color::Blue).fg(Color::White)
    }
    .add_modifier(Modifier::BOLD);
    // One row: a one-cell marker in its colour, then pieces of text, some
    // dimmed; on the cursor all of it in the cursor's colours, the width
    // through.
    let row_line = |marker: char, marker_fg: Color, pieces: Vec<(String, bool)>, cursor: bool| {
        if cursor && is_active {
            let text: String = pieces.into_iter().map(|(text, _)| text).collect();
            let used = 3 + text.width();
            let pad = " ".repeat(width.saturating_sub(used));
            return Line::from(Span::styled(format!(" {marker} {text}{pad}"), cursor_style));
        }
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(marker.to_string(), Style::default().fg(marker_fg)),
            Span::raw(" "),
        ];
        spans.extend(pieces.into_iter().map(|(text, dim)| {
            Span::styled(
                text,
                Style::default().fg(if dim { dim_fg } else { file_fg }),
            )
        }));
        Line::from(spans)
    };
    // The rows with their headers, where the cursor's row is, and whether
    // the line above it is a header, to be kept in sight with it.
    let mut lines: Vec<Line> = Vec::new();
    // What a click on each line selects, as `selected` counts: nothing on
    // a header or a note.
    let mut targets: Vec<Option<usize>> = Vec::new();
    let mut cursor_line = None;
    let mut header_above_cursor = false;
    let offset_cell = match &changes.commit {
        Some(view) => &view.offset,
        None => &changes.offset,
    };
    if let Some(view) = &changes.commit {
        // An unpushed commit entered: its hash and subject as the header,
        // then `..` and the files it changed.
        let commit = &view.commit;
        let count = view.file_list().len();
        let header = format!(" {} {}", commit.short, commit.subject);
        lines.push(Line::from(Span::styled(
            fit_name(&header, width),
            header_style,
        )));
        targets.push(None);
        header_above_cursor = view.selected == 0;
        cursor_line = Some(lines.len() + view.selected.min(count));
        lines.push(row_line(
            ' ',
            file_fg,
            vec![("..".to_string(), false)],
            view.selected == 0,
        ));
        targets.push(Some(0));
        for (idx, file) in view.file_list().iter().enumerate() {
            let pieces = fit_pieces_tail(
                change_row_pieces(file.orig_path.as_deref(), &file.path),
                width.saturating_sub(3),
            );
            lines.push(row_line(
                file.letter,
                git_marker_fg(file.kind, classic_style),
                pieces,
                view.selected == idx + 1,
            ));
            targets.push(Some(idx + 1));
        }
        // Waiting is dimmed; a failure is said in the error red (softened
        // on the classic blue, as a removed diff line), to be read.
        let error_fg = if classic_style {
            classic::DIFF_REMOVED_FG
        } else {
            Color::Red
        };
        let note = match &view.files {
            None => Some((" Reading\u{2026}".to_string(), dim_fg)),
            Some(Err(err)) => Some((format!(" {err}"), error_fg)),
            Some(Ok(files)) if files.is_empty() => Some((" No files changed".to_string(), dim_fg)),
            Some(Ok(_)) => None,
        };
        if let Some((note, fg)) = note {
            lines.push(Line::from(Span::styled(
                fit_name(&note, width),
                Style::default().fg(fg),
            )));
        }
    } else {
        for group in Group::ALL {
            let rows: Vec<(usize, &crate::git_diff::ChangeRow)> = changes
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.group == group)
                .collect();
            if rows.is_empty() {
                continue;
            }
            lines.push(Line::from(Span::styled(
                fit_name(&format!(" {} ({})", group.title(), rows.len()), width),
                header_style,
            )));
            targets.push(None);
            for (n, (idx, row)) in rows.into_iter().enumerate() {
                let is_cursor = idx == changes.selected;
                if is_cursor {
                    cursor_line = Some(lines.len());
                    header_above_cursor = n == 0;
                }
                // " M " before the path.
                let pieces = fit_pieces_tail(
                    change_row_pieces(row.orig_path.as_deref(), &row.path),
                    width.saturating_sub(3),
                );
                lines.push(row_line(
                    row.letter,
                    git_marker_fg(row.kind, classic_style),
                    pieces,
                    is_cursor,
                ));
                targets.push(Some(idx));
            }
        }
        // The branch's commits not on origin yet, newest first: `▸`, the
        // short hash dimmed and the subject, cut at its end.
        if !changes.commits.is_empty() {
            lines.push(Line::from(Span::styled(
                fit_name(&format!(" Unpushed ({})", changes.commits.len()), width),
                header_style,
            )));
            targets.push(None);
            for (n, commit) in changes.commits.iter().enumerate() {
                let is_cursor = changes.rows.len() + n == changes.selected;
                if is_cursor {
                    cursor_line = Some(lines.len());
                    header_above_cursor = n == 0;
                }
                let pieces = fit_pieces_head(
                    vec![
                        (format!("{} ", commit.short), true),
                        (commit.subject.clone(), false),
                    ],
                    width.saturating_sub(3),
                );
                lines.push(row_line('\u{25b8}', file_fg, pieces, is_cursor));
                targets.push(Some(changes.rows.len() + n));
            }
        }
        if lines.is_empty() {
            let note = if changes.is_waiting() {
                " Reading\u{2026}"
            } else {
                " No changes"
            };
            lines.push(Line::from(Span::styled(note, Style::default().fg(dim_fg))));
        }
    }

    // Scrolled only as far as the cursor needs, its group's header kept in
    // sight above the group's first row.
    let height = usize::from(list_area.height);
    let mut offset = offset_cell.get();
    if let Some(at) = cursor_line {
        let top = if header_above_cursor { at - 1 } else { at };
        if top < offset {
            offset = top;
        } else if at >= offset + height {
            offset = at + 1 - height;
        }
    }
    offset = offset.min(lines.len().saturating_sub(height));
    offset_cell.set(offset);
    let shown: Vec<Line> = lines.into_iter().skip(offset).take(height).collect();
    frame.render_widget(Paragraph::new(shown), list_area);
    let targets = targets.into_iter().skip(offset).take(height).collect();

    if show_footer {
        let text = status
            .map(|status| status.status_line(width))
            .unwrap_or_default();
        let style = Style::default().fg(file_fg);
        let status = Paragraph::new(text)
            .style(style)
            .alignment(Alignment::Center);
        draw_pane_footer(frame, area, list_area, status, border_style);
    }
    PaneHits {
        rows: list_area,
        targets,
        headers: Vec::new(),
        title: title_rect(area, &shown_title),
    }
}

/// Where a pane's `title`, left-aligned on its top border, lies.
fn title_rect(area: Rect, title: &str) -> Rect {
    let inside = area.width.saturating_sub(2);
    Rect {
        x: area.x + 1,
        y: area.y,
        width: (Span::raw(title).width() as u16).min(inside),
        height: 1,
    }
}

/// The full-view NC look that goes with the column headers: vertical lines
/// in the spaces between Name, Size, Date and Time, from the header row down to
/// the bottom, teed into the top border (`┬`) and into the status divider
/// or bottom border (`┴`). Drawn over the already-rendered rows, keeping
/// each cell's colors (the cursor bar runs through them, as in NC).
fn draw_column_separators(
    frame: &mut Frame,
    area: Rect,
    list_area: Rect,
    header_area: Option<Rect>,
    columns: Columns,
    border_style: Style,
) {
    let top = header_area.map_or(list_area.y, |header| header.y);
    // The row just below the list: the status divider, or the bottom border
    // when there's no status line — `┴` either way.
    let bottom = list_area.y + list_area.height;
    let border_fg = border_style.fg.unwrap_or(Color::Reset);
    let right_edge = area.x + area.width.saturating_sub(1);
    let lines = columns.lines();

    let buf = frame.buffer_mut();
    for x in lines
        .into_iter()
        .map(|x| list_area.x + x as u16)
        .filter(|&x| x < right_edge)
    {
        for y in top..bottom {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol("│").set_fg(border_fg);
            }
        }
        // Only where the border is plain line, so a long path title on the
        // top border is never cut into.
        if let Some(cell) = buf.cell_mut((x, area.y))
            && cell.symbol() == "─"
        {
            cell.set_symbol("┬");
        }
        if let Some(cell) = buf.cell_mut((x, bottom))
            && cell.symbol() == "─"
        {
            cell.set_symbol("┴");
        }
    }
}

/// The classic NC header row: "Name", "Size", "Date" and "Time" in yellow,
/// each centered over its column (same widths as the rows below), the
/// sorted column followed by the sort arrow — sorting by type marks the Name
/// column, since the extension is part of the name, and sorting by date
/// (date and time together) marks Date. A pane too narrow for a column
/// has no header for it either; when that's the sorted column, the arrow
/// moves to Name, with the sort's own label, so it's still shown.
fn column_header_line(pane: &Pane, columns: Columns) -> Line<'static> {
    let shown = columns.header_cells();
    let sorted_column = match pane.sort_key {
        SortKey::Name | SortKey::Extension => 0,
        SortKey::Size => 1,
        SortKey::Modified => 2,
    };
    let sorted_column = if shown.iter().any(|&(idx, _, _)| idx == sorted_column) {
        sorted_column
    } else {
        0
    };
    let labels = ["Name", "Size", "Date", "Time"];
    let mut spans = Vec::new();
    let mut end = 0;
    for (idx, start, width) in shown {
        let label = labels[idx];
        // The column line, then the margin the values below have.
        spans.push(Span::raw(" ".repeat(start - end)));
        end = start + width;
        let text = if idx == sorted_column {
            let arrow = if pane.sort_descending() {
                '\u{2193}'
            } else {
                '\u{2191}'
            };
            format!("{} {arrow}", pane.sort_key.label())
        } else {
            label.to_string()
        };
        spans.push(Span::styled(
            format!("{text:^width$}"),
            Style::default().fg(SORT_INDICATOR_FG),
        ));
    }
    Line::from(spans)
}

/// How the quick-view pane is to be drawn. `focused` is whether Tab has moved
/// scroll focus onto it; `scroll` is how many lines of a text preview are
/// skipped from the top; `covered` is whether something is open over it.
#[derive(Clone, Copy)]
struct PreviewLook {
    focused: bool,
    scroll: usize,
    /// Sideways, in cells, for text that isn't wrapped.
    scroll_x: usize,
    /// Wrap Lines, shared with the editor.
    wrap: bool,
    classic_style: bool,
    /// Text coloured by its syntax (the setting).
    syntax: bool,
    covered: bool,
    /// Whether the file is shown as hex, and the byte at the top then.
    hex: bool,
    hex_top: u64,
    /// Cells the line numbers take on the left (the setting), for a text
    /// file; 0 for none.
    gutter: usize,
    /// The line numbers' column shaded rather than lined (the setting).
    shaded_gutter: bool,
    /// A status bar at the bottom, as the panes have (the setting, where
    /// the screen has room): the summary there, not on the border.
    status_bar: bool,
}

impl PreviewLook {
    fn of(app: &App, covered: bool, status_bar: bool) -> Self {
        PreviewLook {
            focused: app.preview_focus,
            scroll: app.preview_scroll,
            scroll_x: app.preview_scroll_x,
            wrap: app.wrap_lines,
            classic_style: app.classic_style,
            syntax: app.syntax_highlight,
            covered,
            hex: app.preview_shows_hex(),
            hex_top: app.preview_hex_top,
            gutter: app.preview_gutter,
            shaded_gutter: app.shaded_gutter,
            status_bar,
        }
    }
}

/// The rows the quick view's status bar takes inside a frame `inner_height`
/// rows high: its line and its row, if it's on and a row of the view is
/// left above them. Drawing and scrolling (`set_preview_size`) both go by it.
fn preview_footer_rows(inner_height: u16, status_bar: bool) -> u16 {
    if status_bar && inner_height >= 3 {
        2
    } else {
        0
    }
}

/// The quick view's status bar below `body`, as a pane's: the line across
/// and `text` centred under it in the text's colour, as the pane's own
/// summaries (the repo's changes, the marked files) are.
fn draw_preview_footer(
    frame: &mut Frame,
    area: Rect,
    body: Rect,
    text: Option<String>,
    border_style: Style,
    classic_style: bool,
) {
    let fg = if classic_style {
        classic::FILE_FG
    } else {
        Color::Reset
    };
    let status = Paragraph::new(text.unwrap_or_default())
        .style(Style::default().fg(fg))
        .alignment(Alignment::Center);
    draw_pane_footer(frame, area, body, status, border_style);
}

/// Quick-view: renders a live preview of `source`'s selected entry, in
/// place of the opposite pane's own listing (Ctrl+Q).
fn draw_preview_pane(
    frame: &mut Frame,
    area: Rect,
    source: &Pane,
    look: PreviewLook,
    images: &mut ImagePreview,
    find: Option<&crate::app::PreviewFind>,
    title_hit: &mut Rect,
) {
    let PreviewLook {
        focused,
        scroll,
        scroll_x,
        wrap,
        classic_style,
        syntax,
        covered,
        hex,
        hex_top,
        gutter: line_gutter,
        shaded_gutter,
        status_bar,
    } = look;
    let title = source.preview_title().to_string_lossy().into_owned();
    // A diff says which.
    let label = match preview::diff_request(source) {
        Some(request) if !request.path.ends_with('/') => match request.kind {
            crate::git_diff::DiffKind::Staged => "Staged diff",
            crate::git_diff::DiffKind::Worktree => "Diff",
            crate::git_diff::DiffKind::Head => "Diff with HEAD",
            crate::git_diff::DiffKind::Untracked => "New file",
            crate::git_diff::DiffKind::Commit => "Commit diff",
        },
        _ => preview::compressed_kind(source).map_or("Preview", |kind| kind.view_label()),
    };
    // The hex view says so, and of what ("Hex, xz, decompressed").
    let hex_data = hex.then(|| preview::hex_source(source)).flatten();
    let hex_label;
    let label = match (&hex_data, preview::compressed_kind(source)) {
        (Some(_), Some(kind)) => {
            hex_label = format!("Hex, {}", kind.view_label());
            hex_label.as_str()
        }
        (Some(_), None) => "Hex",
        (None, _) => label,
    };

    let border_style = if classic_style {
        let fg = if focused {
            classic::ACTIVE_BORDER_FG
        } else {
            classic::INACTIVE_BORDER_FG
        };
        Style::default().fg(fg).add_modifier(Modifier::BOLD)
    } else if focused {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    *title_hit = labelled_title_rect(area, &title, label);
    let mut block = titled_with_label(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style),
        &title,
        label,
        area.width,
    );
    if classic_style {
        block = block.style(Style::default().bg(classic::BG).fg(classic::FILE_FG));
    }

    // The view's rows: inside the frame, above the status bar if it's on.
    let mut inner = block.inner(area);
    let footer = preview_footer_rows(inner.height, status_bar) > 0;
    if footer {
        inner.height -= 2;
    }

    if let Some(data) = hex_data {
        crate::syntax::forget();
        draw_hex(
            frame,
            area,
            block,
            HexPlace {
                body: inner,
                footer: footer.then_some(border_style),
            },
            &data,
            hex_top,
            classic_style,
        );
        return;
    }

    if images.is_detected()
        && !source.in_archive()
        && let Some(entry) = source.selected_entry()
        && !entry.is_dir
        && preview::is_image(&entry.name)
        && let Some(path) = source.preview_target()
    {
        crate::syntax::forget();
        frame.render_widget(block, area);
        if footer {
            draw_preview_footer(frame, area, inner, None, border_style, classic_style);
        }
        if !covered {
            draw_preview_image(frame, inner, images, &path);
        }
        return;
    }

    // The scroll offset is in screen rows: whole entries for a listing,
    // and for text the rows it's laid out in — the editor's own, so a file
    // looks the same in F3 as in F4 (wrapped where it wraps, or cut at the
    // edge and scrolled sideways, tabs and odd characters drawn alike).
    let text_style = if classic_style {
        Style::default().fg(classic::FILE_FG)
    } else {
        Style::default().fg(Color::Reset)
    };
    // The view's rows, as above, less the find bar's: if open, it takes
    // their last (searching this file).
    let body = inner;
    let find = find.filter(|find| source.preview_target().as_ref() == Some(&find.target));
    let bar_area = find
        .filter(|find| find.text.find.is_some() && inner.height > 1)
        .map(|_| {
            inner.height -= 1;
            Rect {
                y: inner.y + inner.height,
                height: 1,
                ..inner
            }
        });
    let editor_look = EditorLook::of(classic_style);
    let mut is_text = false;
    let mut colours = None;
    let content = preview::build_preview(source);
    // What the status bar (or the bottom border) says of it, as much as
    // fits between the corners.
    let status = fit_status(
        &preview_status(&content),
        area.width.saturating_sub(2) as usize,
    );
    let lines: Vec<Line> = match content {
        PreviewContent::Empty => Vec::new(),
        PreviewContent::Directory(entries) => entries
            .into_iter()
            .skip(scroll)
            .map(|entry| {
                let style = if entry.is_dir {
                    let fg = if classic_style {
                        classic::DIR_FG
                    } else {
                        Color::Cyan
                    };
                    Style::default().fg(fg).add_modifier(Modifier::BOLD)
                } else if classic_style {
                    Style::default().fg(classic::FILE_FG)
                } else {
                    Style::default().fg(Color::Reset)
                };
                Line::from(Span::styled(entry.name, style))
            })
            .collect(),
        PreviewContent::Binary(size) => vec![Line::from(Span::styled(
            format!("<Binary file> ({size} bytes)"),
            Style::default().fg(Color::DarkGray),
        ))],
        PreviewContent::Loading => vec![Line::from(Span::styled(
            "Reading…",
            Style::default().fg(Color::DarkGray),
        ))],
        PreviewContent::Error(err) => vec![Line::from(Span::styled(
            format!("Cannot preview: {err}"),
            Style::default().fg(Color::Red),
        ))],
        content @ (PreviewContent::Text(_) | PreviewContent::Diff(_)) => {
            is_text = true;
            let (text_lines, classes, readable) = match &content {
                PreviewContent::Text(lines) => (lines.as_slice(), None, false),
                PreviewContent::Diff(diff) => (
                    diff.lines.as_slice(),
                    Some(diff.classes.as_slice()),
                    diff.readable,
                ),
                _ => (&[][..], None, false),
            };
            // Line numbers (the setting) take the left of the text's width;
            // a diff's, a column for the old file's and one for the new's.
            let gutter = line_gutter;
            let gutter_look = GutterLook {
                classic_style,
                shaded: shaded_gutter,
            };
            let diff_numbers = match &content {
                PreviewContent::Diff(diff) if gutter > 0 => {
                    Some((&diff.numbers, crate::git_diff::number_widths(diff)))
                }
                _ => None,
            };
            let cols = (inner.width as usize).saturating_sub(gutter);
            let height = inner.height as usize;
            let wrap_at = wrap.then(|| editor::wrap_width_for(cols));
            let scroll_x = if wrap { 0 } else { scroll_x };
            let mut rows = Vec::with_capacity(height);
            let mut skip = scroll;
            // As in the editor: the current match is the selection.
            let selection = find.and_then(|find| find.text.selection());
            // Syntax colours for the lines on screen, as far as they've
            // come (the rest plain till then).
            if let PreviewContent::Text(lines) = &content
                && syntax
                && let Some(name) = preview::syntax_name(source)
            {
                let first = content.line_at_row(scroll, cols, wrap);
                colours = Some(crate::syntax::visible(
                    &lines.lines,
                    &name,
                    first,
                    first + height,
                ));
            }
            let plain_style = |line: usize, col: usize| {
                colours
                    .as_ref()
                    .and_then(|colours| colours.category(line, col))
                    .map_or(text_style, |category| syntax_style(category, classic_style))
            };
            let find_style = |line: usize, col: usize| {
                if let Some(classes) = classes {
                    return diff_line_style(classes[line], readable, classic_style, text_style);
                }
                let pos = Pos::new(line, col);
                if selection.is_some_and(|(start, end)| start <= pos && pos < end) {
                    return editor_look.selected;
                }
                let found = find
                    .and_then(|find| find.text.find.as_ref())
                    .is_some_and(|bar| {
                        bar.matches_on(line)
                            .iter()
                            .any(|(start, end)| start.col <= col && col < end.col)
                    });
                if found {
                    editor_look.found
                } else {
                    plain_style(line, col)
                }
            };
            for (line_idx, line) in text_lines.iter().enumerate() {
                if rows.len() == height {
                    break;
                }
                // Unwrapped, a line is one row: no need to lay it out to
                // pass it by.
                if wrap_at.is_none() && skip > 0 {
                    skip -= 1;
                    continue;
                }
                let layout = editor::LineLayout::new(line, wrap_at);
                let count = layout.starts.len();
                if skip >= count {
                    skip -= count;
                    continue;
                }
                for idx in skip..count {
                    if rows.len() == height {
                        break;
                    }
                    let end = layout
                        .starts
                        .get(idx + 1)
                        .copied()
                        .unwrap_or(layout.chars.len());
                    let mut row = text_row_line(
                        &layout,
                        (layout.starts[idx], end),
                        scroll_x,
                        cols,
                        |col| find_style(line_idx, col),
                        None,
                    );
                    // A readable diff's added and removed lines are a band
                    // of colour across, empty ones too.
                    if let Some(classes) = classes
                        && readable
                        && matches!(
                            classes[line_idx],
                            crate::git_diff::LineClass::Added | crate::git_diff::LineClass::Removed
                        )
                    {
                        let style = find_style(line_idx, 0);
                        let fill = cols.saturating_sub(row.width());
                        row.spans.push(Span::styled(" ".repeat(fill), style));
                    }
                    // Outside the readable view's bands, so the numbers
                    // read the same on every line.
                    if let Some((numbers, widths)) = diff_numbers {
                        let (old, new) = match numbers.get(line_idx) {
                            Some(&numbers) if idx == 0 => numbers,
                            _ => (None, None),
                        };
                        let columns = [(old, widths.0), (new, widths.1)];
                        row.spans
                            .splice(0..0, gutter_columns_span(&columns, gutter_look));
                    } else if gutter > 0 {
                        let number = (idx == 0).then_some(line_idx + 1);
                        row.spans
                            .splice(0..0, gutter_span(number, gutter, gutter_look));
                    }
                    rows.push(row);
                }
                skip = 0;
            }
            // Past the end, the numbers' cells stay blank but the thin line
            // runs on down, a separator the whole height.
            while gutter > 0 && rows.len() < height {
                let blank = match diff_numbers {
                    Some((_, widths)) => {
                        gutter_columns_span(&[(None, widths.0), (None, widths.1)], gutter_look)
                    }
                    None => gutter_span(None, gutter, gutter_look),
                };
                rows.push(Line::from(blank.to_vec()));
            }
            rows
        }
    };

    if colours.is_none() {
        crate::syntax::forget();
    }

    let (block, status) = match status {
        // Right, where the hex view has its place.
        Some(status) if !footer => (block.title_bottom(Line::from(status).right_aligned()), None),
        status => (block, status),
    };
    // The text inside, the frame round it: the find bar's row is the
    // frame's to keep clear.
    frame.render_widget(block, area);
    if footer {
        draw_preview_footer(frame, area, body, status, border_style, classic_style);
    }
    let mut paragraph = Paragraph::new(lines);
    // Listings and notes may wrap as they always did; text is already laid
    // out to fit.
    if !is_text {
        paragraph = paragraph.wrap(Wrap { trim: false });
    }
    frame.render_widget(paragraph, inner);
    if let (Some(bar_area), Some(find)) = (bar_area, find)
        && let Some(bar) = &find.text.find
    {
        let note = if find.truncated { " (first 1 MB)" } else { "" };
        let cursor = draw_find_bar(frame, bar_area, bar, note, classic_style, editor_look);
        if focused
            && !covered
            && let Some(cursor) = cursor
        {
            frame.set_cursor_position(cursor);
        }
    }
}

/// The parts of the quick view's status line for `content`, most useful
/// first: a text's lines, words, size and encoding (counts of only its
/// start, if that's all that was read, marked "+"), a diff's added and
/// removed lines, a listing's files and directories. All counted when the
/// preview was read; nothing for the rest.
fn preview_status(content: &PreviewContent) -> Vec<String> {
    let count = |n: usize, one: &str, many: &str, cut: bool| {
        let more = if cut { "+" } else { "" };
        let noun = if n == 1 && !cut { one } else { many };
        format!("{}{more} {noun}", with_thousands_separators(n as u64))
    };
    match content {
        PreviewContent::Text(text) => {
            let stats = &text.stats;
            let mut parts = vec![
                count(stats.lines, "line", "lines", stats.cut),
                count(stats.words, "word", "words", stats.cut),
            ];
            parts.extend(stats.size.map(human_bytes));
            parts.extend(stats.encoding.map(str::to_string));
            parts
        }
        // A note alone ("Binary file differs", "No differences") says it.
        PreviewContent::Diff(diff) if diff.added + diff.removed > 0 => {
            let first = if diff.cut { " (first 1 MB)" } else { "" };
            vec![format!(
                "+{} \u{2212}{}{first}",
                with_thousands_separators(diff.added as u64),
                with_thousands_separators(diff.removed as u64)
            )]
        }
        PreviewContent::Directory(entries) => {
            let dirs = entries.iter().filter(|entry| entry.is_dir).count();
            vec![format!("{} files, {dirs} dirs", entries.len() - dirs)]
        }
        _ => Vec::new(),
    }
}

/// `parts` joined by " · " in at most `width` cells: whole parts dropped
/// from the right till it fits, nothing if not even the first does.
fn fit_status(parts: &[String], width: usize) -> Option<String> {
    let mut status = String::new();
    for part in parts {
        let joined = if status.is_empty() {
            part.clone()
        } else {
            format!("{status} \u{b7} {part}")
        };
        if Span::raw(joined.as_str()).width() > width {
            break;
        }
        status = joined;
    }
    (!status.is_empty()).then_some(status)
}

/// Where the hex dump goes in the quick view's frame: its rows, and the
/// status bar's line style if there's one below.
struct HexPlace {
    body: Rect,
    footer: Option<Style>,
}

/// The quick view's hex dump of `data` in the framed `area`: rows from the
/// one `top` is in (no further than puts the last row at the bottom), laid
/// out for the width, and where it is — `0x1A40 / 4.2 GB  37%` — on the
/// status bar, or else the bottom border.
fn draw_hex(
    frame: &mut Frame,
    area: Rect,
    block: Block,
    place: HexPlace,
    data: &crate::hex::HexData,
    top: u64,
    classic_style: bool,
) {
    use crate::hex::{HexLayout, Part};
    let inner = place.body;
    let layout = HexLayout::for_width(inner.width as usize, data.len);
    let per_row = layout.per_row as u64;
    let height = inner.height as u64;
    let max_row = layout.rows(data.len).saturating_sub(height);
    let first = (top / per_row).min(max_row) * per_row;
    let shown = (height * per_row) as usize;
    let style = |part: Part| {
        let fg = match (part, classic_style) {
            (Part::Offset | Part::Zero | Part::Control, true) => classic::INACTIVE_BORDER_FG,
            (Part::Byte | Part::Gap, true) => classic::FILE_FG,
            (Part::Char, true) => classic::DIR_FG,
            (Part::Offset | Part::Zero | Part::Control, false) => Color::DarkGray,
            (Part::Byte | Part::Gap | Part::Char, false) => Color::Reset,
        };
        Style::default().fg(fg)
    };
    let lines: Vec<Line> = match data.bytes(first, shown) {
        Ok(bytes) => bytes
            .chunks(layout.per_row)
            .enumerate()
            .map(|(idx, row)| {
                let offset = first + idx as u64 * per_row;
                Line::from(
                    crate::hex::row_parts(layout, offset, row)
                        .into_iter()
                        .map(|(part, text)| Span::styled(text, style(part)))
                        .collect::<Vec<_>>(),
                )
            })
            .collect(),
        Err(err) => vec![Line::from(Span::styled(
            format!("Cannot preview: {err}"),
            Style::default().fg(Color::Red),
        ))],
    };
    let end = (first + shown as u64).min(data.len);
    let percent = (end * 100).checked_div(data.len).unwrap_or(100);
    let of = match data.size {
        Some(size) if data.cut => {
            format!("first {} of {}", human_bytes(data.len), human_bytes(size))
        }
        Some(size) => human_bytes(size),
        None => format!("first {}", human_bytes(data.len)),
    };
    let position = format!("0x{first:X} / {of}  {percent}%");
    let fits = position.chars().count() + 2 <= area.width as usize;
    let block = if fits && place.footer.is_none() {
        block.title_bottom(Line::from(position.clone()).right_aligned())
    } else {
        block
    };
    frame.render_widget(block, area);
    if let Some(border_style) = place.footer {
        let text = fits.then_some(position);
        draw_preview_footer(frame, area, inner, text, border_style, classic_style);
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// A diff line's colour: muted, from the palette in use — added green,
/// removed red, hunk headers cyan, file headers bold, notes dimmed. In the
/// readable view (no `+`/`-` to tell them apart) added and removed lines
/// get a green and a red background instead, dark text on it, and the
/// separators the hunk headers' colour.
fn diff_line_style(
    class: crate::git_diff::LineClass,
    readable: bool,
    classic_style: bool,
    text_style: Style,
) -> Style {
    use crate::git_diff::LineClass;
    let fg = |default: Color, classic: Color| {
        Style::default().fg(if classic_style { classic } else { default })
    };
    let bg = |default: Color, classic: Color| {
        let (bg, fg) = if classic_style {
            (classic, classic::DIFF_BG_TEXT_FG)
        } else {
            (default, Color::Black)
        };
        Style::default().bg(bg).fg(fg)
    };
    match class {
        LineClass::FileHeader => text_style.add_modifier(Modifier::BOLD),
        LineClass::Hunk | LineClass::Separator => fg(Color::Cyan, classic::DIFF_HUNK_FG),
        LineClass::Added if readable => bg(Color::Green, classic::DIFF_ADDED_BG),
        LineClass::Removed if readable => bg(Color::Red, classic::DIFF_REMOVED_BG),
        LineClass::Added => fg(Color::Green, classic::DIFF_ADDED_FG),
        LineClass::Removed => fg(Color::Red, classic::DIFF_REMOVED_FG),
        LineClass::Context => text_style,
        // Notes ("Binary file differs", "\ No newline at end of file")
        // are there to be read: grey, not the faint `DarkGray`.
        LineClass::Note => fg(Color::Gray, classic::DIFF_NOTE_FG),
    }
}

/// How the line numbers' column looks: in which palette, and parted from
/// the text by a thin line or by a shade of its own (the setting).
#[derive(Clone, Copy, Default)]
struct GutterLook {
    classic_style: bool,
    shaded: bool,
}

/// A row's cells of the line numbers' column, `gutter` wide: `number`
/// right-aligned, a space and a thin line that parts it from the text, or
/// just the line (a wrapped line's further rows).
fn gutter_span(number: Option<usize>, gutter: usize, look: GutterLook) -> [Span<'static>; 2] {
    gutter_columns_span(&[(number, gutter.saturating_sub(2))], look)
}

/// A row's cells of line numbers in columns (a diff's: the old file's and
/// the new's), each `(number, digits)`: the number right-aligned or blank,
/// and a space; then the thin line. A column 0 digits wide (a side with no
/// numbers) isn't there. The numbers are readable but a step back from the
/// text, the line a step further. Shaded, there's no line: the numbers sit
/// a cell further right, one space before the text, and every cell has the
/// shade behind it — as wide as with the line, so the text doesn't move.
fn gutter_columns_span(columns: &[(Option<usize>, usize)], look: GutterLook) -> [Span<'static>; 2] {
    let (number_fg, line_fg) = if look.classic_style {
        (classic::LINE_NUMBER_FG, classic::LINE_NUMBER_LINE_FG)
    } else {
        (Color::Gray, Color::DarkGray)
    };
    let mut text = String::new();
    if look.shaded {
        text.push(' ');
    }
    for &(number, width) in columns.iter().filter(|&&(_, width)| width > 0) {
        match number {
            Some(number) => text.push_str(&format!("{number:>width$} ")),
            None => text.push_str(&" ".repeat(width + 1)),
        }
    }
    if look.shaded {
        let style = Style::default()
            .fg(number_fg)
            .bg(gutter_shade(look.classic_style));
        return [Span::styled(text, style), Span::styled("", style)];
    }
    [
        Span::styled(text, Style::default().fg(number_fg)),
        Span::styled("\u{2502}", Style::default().fg(line_fg)),
    ]
}

/// The shade behind the line numbers' column, when it's shaded rather than
/// lined: just off the text's background, and off the editor's cursor-line
/// band too.
fn gutter_shade(classic_style: bool) -> Color {
    if classic_style {
        classic::GUTTER_BG
    } else {
        GUTTER_BG
    }
}

/// The editor's line numbers' style for the cursor's line: brighter than
/// the rest, white and bold (on the classic blue, its own fixed white).
fn current_line_number_style(classic_style: bool) -> Style {
    let fg = if classic_style {
        classic::CURRENT_LINE_NUMBER_FG
    } else {
        Color::White
    };
    Style::default().fg(fg).add_modifier(Modifier::BOLD)
}

/// The faint band behind the editor's cursor line (with line numbers on).
fn current_line_bg(classic_style: bool) -> Color {
    if classic_style {
        classic::CURRENT_LINE_BG
    } else {
        CURRENT_LINE_BG
    }
}

/// A syntax colour from the palette in use. On the classic blue, the DOS
/// palette's light colours (fixed RGB, as all of `classic`); with the
/// terminal's theme, its own named colours, so they follow the theme.
fn syntax_style(category: crate::syntax::Category, classic_style: bool) -> Style {
    use crate::syntax::Category;
    let fg = |terminal: Color, classic: Color| {
        Style::default().fg(if classic_style { classic } else { terminal })
    };
    match category {
        // Grey, a step back from the text but readable on a dark
        // background (`DarkGray` is too faint there), and in italics, as
        // many themes' grey is the text's own colour.
        Category::Comment => {
            let style = fg(Color::Gray, classic::SYNTAX_COMMENT_FG);
            if classic_style {
                style
            } else {
                style.add_modifier(Modifier::ITALIC)
            }
        }
        Category::String => fg(Color::Green, classic::SYNTAX_STRING_FG),
        Category::Constant => fg(Color::Magenta, classic::SYNTAX_CONSTANT_FG),
        Category::Keyword => fg(Color::Yellow, classic::SYNTAX_KEYWORD_FG),
        Category::Type => fg(Color::Cyan, classic::SYNTAX_TYPE_FG),
        Category::Function => {
            fg(Color::Reset, classic::SYNTAX_FUNCTION_FG).add_modifier(Modifier::BOLD)
        }
    }
}

/// The picture centered in `area`, or a line saying why it isn't there.
fn draw_preview_image(
    frame: &mut Frame,
    area: Rect,
    images: &mut ImagePreview,
    path: &std::path::Path,
) {
    let size = ratatui::layout::Size::new(area.width, area.height);
    let note = |text: String, color: Color| {
        Paragraph::new(Line::from(Span::styled(text, Style::default().fg(color))))
            .wrap(Wrap { trim: false })
    };
    match images.state_for(path, size) {
        ImageState::Ready(picture) => {
            let drawn = picture.size();
            let centered = Rect {
                x: area.x + area.width.saturating_sub(drawn.width) / 2,
                y: area.y + area.height.saturating_sub(drawn.height) / 2,
                width: drawn.width.min(area.width),
                height: drawn.height.min(area.height),
            };
            frame.render_widget(Image::new(picture), centered);
        }
        ImageState::Loading => {
            frame.render_widget(note("Loading image...".to_string(), Color::DarkGray), area);
        }
        ImageState::Failed(err) => {
            frame.render_widget(note(format!("Cannot preview: {err}"), Color::Red), area);
        }
    }
}

/// The editor's selection — the find bar's current match included, which is
/// selected — in both palettes: the marked-files yellow, under dark text.
const SELECTION_BG: Color = MARKED_FG;

/// The band behind the editor's cursor line, with the terminal's colours: a
/// dark grey, just off a dark background (fixed, as `DarkGray` is far too
/// strong in many themes).
const CURRENT_LINE_BG: Color = Color::Rgb(0x30, 0x30, 0x30);

/// The shaded line numbers' column, with the terminal's colours: a step
/// darker than the cursor-line band, so text, numbers and band read as
/// three tones on a dark background.
const GUTTER_BG: Color = Color::Rgb(0x24, 0x24, 0x24);

/// The find bar's other matches: turquoise, under dark text, so they can't
/// be taken for the selection.
const FIND_MATCH_BG: Color = Color::Rgb(0x55, 0xdd, 0xdd);

/// The colors the editor draws its text in — and the quick view its find.
#[derive(Clone, Copy)]
struct EditorLook {
    text: Style,
    selected: Style,
    found: Style,
}

impl EditorLook {
    fn of(classic_style: bool) -> Self {
        // Black, not the terminal's own dark color, which some themes make
        // too light to read on these.
        let selected = Style::default().fg(Color::Rgb(0, 0, 0)).bg(SELECTION_BG);
        let found = Style::default().fg(Color::Rgb(0, 0, 0)).bg(FIND_MATCH_BG);
        let text = if classic_style {
            Style::default().fg(classic::FILE_FG).bg(classic::BG)
        } else {
            // Like the file names: the terminal's own text color.
            Style::default().fg(Color::Reset)
        };
        EditorLook {
            text,
            selected,
            found,
        }
    }
}

/// The built-in editor in `area`: a framed text area titled with the file's
/// path, the find bar while it's open, and a status line. The cursor is the
/// terminal's own (unless `show_cursor` is off because something covers
/// the editor). With `syntax`, code is coloured as in the quick view; with
/// `line_numbers`, they're down the left of the text. Returns the text area
/// (right of the numbers), for the mouse.
fn draw_editor(
    frame: &mut Frame,
    area: Rect,
    editor: &mut Editor,
    (classic_style, syntax, line_numbers, shaded_gutter): (bool, bool, bool, bool),
    (focused, show_cursor): (bool, bool),
    standalone: bool,
) -> (Rect, Rect) {
    // Without the keyboard (Tab gave it to the file list), framed like an
    // inactive pane, the selection still there but dimmed.
    let border_style = match (classic_style, focused) {
        (true, true) => Style::default()
            .fg(classic::ACTIVE_BORDER_FG)
            .add_modifier(Modifier::BOLD),
        (true, false) => Style::default()
            .fg(classic::INACTIVE_BORDER_FG)
            .add_modifier(Modifier::BOLD),
        (false, true) => Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
        (false, false) => Style::default().fg(Color::DarkGray),
    };
    let mut look = EditorLook::of(classic_style);
    if !focused {
        look.selected = Style::default().fg(Color::White).bg(Color::DarkGray);
    }

    let title = if editor.untitled {
        editor.file_name()
    } else {
        editor.path.display().to_string()
    };
    // Marked as Notepad marks its title, on the border where the eye goes
    // first.
    let label = if editor.is_modified() {
        "Editing*"
    } else {
        "Editing"
    };
    // An untitled text has no path to copy.
    let title_hit = if editor.untitled {
        Rect::default()
    } else {
        labelled_title_rect(area, &title, label)
    };
    let mut block = titled_with_label(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style),
        &title,
        label,
        area.width,
    );
    if classic_style {
        block = block.style(look.text);
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // From the bottom up: the status line, the find bar, and a divider
    // between them and the text like the panes' own footer.
    let mut text_area = inner;
    let take_bottom_row = |text_area: &mut Rect| {
        (text_area.height > 0).then(|| {
            text_area.height -= 1;
            Rect {
                y: text_area.y + text_area.height,
                height: 1,
                ..*text_area
            }
        })
    };
    let status_area = take_bottom_row(&mut text_area);
    let find_area = if editor.find.is_some() {
        take_bottom_row(&mut text_area)
    } else {
        None
    };
    let divider_area = if text_area.height >= 3 {
        take_bottom_row(&mut text_area)
    } else {
        None
    };
    // Line numbers, if on, take the text area's left: the text (and the
    // mouse's columns, measured from the area returned) start after them.
    let gutter = if line_numbers {
        editor::gutter_width(editor.line_count(), text_area.width as usize)
    } else {
        0
    };
    let gutter_area = Rect {
        width: gutter as u16,
        ..text_area
    };
    text_area.x += gutter as u16;
    text_area.width -= gutter as u16;

    editor.scroll_into_view(text_area.height as usize, text_area.width as usize);
    let rows = editor.screen_rows(text_area.height as usize);
    // With line numbers on, the cursor's line stands out: its number
    // brighter, and a faint band behind all its rows.
    let current_line = line_numbers.then(|| editor.cursor().line);
    if gutter > 0 {
        let gutter_look = GutterLook {
            classic_style,
            shaded: shaded_gutter,
        };
        // Past the end, blank numbers but the thin line (or the shade) on
        // down to the bottom, a separator the whole height.
        let numbers: Vec<Line> = rows
            .iter()
            .map(|row| {
                let number = (row.start == 0).then_some(row.line + 1);
                let mut spans = gutter_span(number, gutter, gutter_look);
                if current_line == Some(row.line) {
                    // On the shade, if any.
                    spans[0].style = spans[0]
                        .style
                        .patch(current_line_number_style(classic_style));
                }
                Line::from(spans.to_vec())
            })
            .chain(std::iter::repeat_with(|| {
                Line::from(gutter_span(None, gutter, gutter_look).to_vec())
            }))
            .take(gutter_area.height as usize)
            .collect();
        frame.render_widget(Paragraph::new(numbers).style(look.text), gutter_area);
    }
    // Syntax colours for the lines on screen, as far as they've come (the
    // rest plain till then, or as they were before the last edit).
    let colours = match (rows.first(), rows.last()) {
        _ if !syntax => {
            editor.forget_syntax();
            crate::syntax::Visible::default()
        }
        (Some(top), Some(bottom)) => editor.syntax_colours(top.line, bottom.line),
        _ => crate::syntax::Visible::default(),
    };
    let text_look = (look, &colours, classic_style);
    let lines: Vec<Line> = rows
        .iter()
        .map(|row| editor_row_line(editor, row, text_area.width as usize, text_look))
        .collect();
    frame.render_widget(Paragraph::new(lines).style(look.text), text_area);
    // The band goes only where the text's own background is, so the
    // selection and find matches keep theirs.
    if let Some(current) = current_line {
        let text_bg = look.text.bg.unwrap_or(Color::Reset);
        let band = current_line_bg(classic_style);
        let buf = frame.buffer_mut();
        for (y, _) in rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.line == current)
        {
            for x in text_area.x..text_area.x + text_area.width {
                if let Some(cell) = buf.cell_mut((x, text_area.y + y as u16))
                    && cell.bg == text_bg
                {
                    cell.set_bg(band);
                }
            }
        }
    }

    if let Some(divider) = divider_area {
        frame.render_widget(
            Paragraph::new("\u{2500}".repeat(divider.width as usize)).style(border_style),
            divider,
        );
        let buf = frame.buffer_mut();
        if let Some(cell) = buf.cell_mut((area.x, divider.y)) {
            cell.set_symbol("\u{251c}").set_style(border_style);
        }
        if let Some(cell) = buf.cell_mut((area.x + area.width.saturating_sub(1), divider.y)) {
            cell.set_symbol("\u{2524}").set_style(border_style);
        }
    }

    let mut cursor = editor.cursor_in_view().map(|(row, x)| {
        ratatui::layout::Position::new(text_area.x + x as u16, text_area.y + row as u16)
    });
    if let (Some(find_area), Some(bar)) = (find_area, &editor.find) {
        cursor = draw_find_bar(frame, find_area, bar, "", classic_style, look);
    }
    if let Some(status_area) = status_area {
        frame.render_widget(
            Paragraph::new(editor_status_line(
                editor,
                status_area.width as usize,
                focused,
                standalone,
            ))
            .style(look.text),
            status_area,
        );
    }
    if show_cursor && let Some(position) = cursor {
        frame.set_cursor_position(position);
    }
    (text_area, title_hit)
}

/// Cells of path a pane keeps before its label gives way to it.
const MIN_TITLE_PATH: usize = 8;

/// The top border of a box `width` cells wide showing `path` and what it
/// is (`label`: "Preview", "Editing"): the path on the left, cut from the
/// left to fit, and the label on the right, a space apart so the two can
/// never run into each other. Where there isn't room for the label and a
/// useful bit of the path, the label goes.
fn titled_with_label<'a>(block: Block<'a>, path: &str, label: &'a str, width: u16) -> Block<'a> {
    match fitted_path_title(path, label, width) {
        (title, true) => block
            .title(title)
            .title_top(Line::from(label).right_aligned()),
        (title, false) => block.title(title),
    }
}

/// The path as `titled_with_label` shows it, and whether the label fits
/// beside it.
fn fitted_path_title(path: &str, label: &str, width: u16) -> (String, bool) {
    let inside = width.saturating_sub(2) as usize;
    let label_width = label.chars().count();
    if inside >= label_width + 1 + MIN_TITLE_PATH {
        (fit_path_title(path, inside - label_width - 1), true)
    } else {
        (fit_path_title(path, inside), false)
    }
}

/// Where `titled_with_label` puts the path on the top border of `area`.
fn labelled_title_rect(area: Rect, path: &str, label: &str) -> Rect {
    title_rect(area, &fitted_path_title(path, label, area.width).0)
}

/// `path` in at most `width` cells: cut from the left (`…/src/main.rs`) when
/// it's too long, so the file's own name is what stays in sight.
fn fit_path_title(path: &str, width: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if Span::raw(path).width() <= width {
        return path.to_string();
    }
    let mut tail = String::new();
    let mut used = 1;
    for &c in chars.iter().rev() {
        let w = Span::raw(c.to_string()).width();
        if used + w > width {
            break;
        }
        used += w;
        tail.insert(0, c);
    }
    format!("\u{2026}{tail}")
}

/// One screen row of the editor's text, `cols` cells wide from the view's
/// horizontal scroll, with the selection and find matches highlighted and a
/// selected line break as one highlighted cell after the text. The rest is
/// in its syntax colour from `colours`, if it has one (on the palette of
/// `classic_style`).
fn editor_row_line(
    editor: &Editor,
    row: &ScreenRow,
    cols: usize,
    (look, colours, classic_style): (EditorLook, &crate::syntax::Visible, bool),
) -> Line<'static> {
    // Shared by every screen row of the line, and kept between frames.
    let layout = editor.line_layout(row.line);
    let selection = editor.selection();
    let matches = editor
        .find
        .as_ref()
        .map_or(&[][..], |bar| bar.matches_on(row.line));
    let mut next_match = 0;
    let is_selected = |pos: Pos| selection.is_some_and(|(start, end)| start <= pos && pos < end);
    let style_at = |col: usize| {
        while next_match < matches.len() && matches[next_match].1.col <= col {
            next_match += 1;
        }
        if is_selected(Pos::new(row.line, col)) {
            look.selected
        } else if matches
            .get(next_match)
            .is_some_and(|(start, _)| start.col <= col)
        {
            look.found
        } else {
            // Only the colour: the classic background stays.
            colours
                .category(row.line, col)
                .map_or(look.text, |category| {
                    look.text.patch(syntax_style(category, classic_style))
                })
        }
    };
    let line_break =
        (row.last && is_selected(Pos::new(row.line, layout.chars.len()))).then_some(look.selected);
    text_row_line(
        &layout,
        (row.start, row.end),
        editor.scroll_x(),
        cols,
        style_at,
        line_break,
    )
}

/// A screen row of text — characters `start..end` of the line laid out in
/// `layout` — as the editor draws it, and the quick view too, so a file
/// looks the same in both: `cols` cells from column `scroll_x`, tabs as
/// spaces to the next stop, control and direction marks as visible glyphs,
/// a wide letter cut by either edge as blank cells. `style_at` colors each
/// character (asked in order); `line_break`, if given, is one cell of that
/// style after the text.
fn text_row_line(
    layout: &editor::LineLayout,
    (start, end): (usize, usize),
    scroll_x: usize,
    cols: usize,
    mut style_at: impl FnMut(usize) -> Style,
    line_break: Option<Style>,
) -> Line<'static> {
    let chars = &layout.chars;
    let end_x = scroll_x + cols;
    let mut spans: Vec<Span<'static>> = Vec::new();
    let push = |spans: &mut Vec<Span<'static>>, text: String, style: Style| match spans.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push_str(&text),
        _ => spans.push(Span::styled(text, style)),
    };
    // Scrolled far along a long line, start near the first cell shown.
    let (from, mut x) = layout.seek(start, scroll_x);
    for (col, &c) in chars.iter().enumerate().take(end).skip(from) {
        let width = editor::char_width(c, x);
        if width == 0 {
            // A combining mark goes with the letter before it.
            if x > scroll_x && x <= end_x {
                let style = spans
                    .last()
                    .map_or_else(|| style_at(col), |span| span.style);
                push(&mut spans, c.to_string(), style);
            }
            continue;
        }
        if x + width <= scroll_x {
            x += width;
            continue;
        }
        if x >= end_x {
            break;
        }
        let style = style_at(col);
        let text = if c == '\t' || x < scroll_x || x + width > end_x {
            " ".repeat((x + width).min(end_x) - x.max(scroll_x))
        } else {
            editor::display_glyph(c).to_string()
        };
        push(&mut spans, text, style);
        x += width;
    }
    if let Some(style) = line_break
        && x >= scroll_x
        && x < end_x
    {
        push(&mut spans, " ".to_string(), style);
    }
    Line::from(spans)
}

/// The find bar: the search text in a field (preselected text shown as
/// such, so it's clear typing replaces it) and the match count. Returns
/// where the cursor goes, in the field.
fn draw_find_bar(
    frame: &mut Frame,
    area: Rect,
    bar: &editor::FindBar,
    note: &str,
    classic_style: bool,
    look: EditorLook,
) -> Option<ratatui::layout::Position> {
    let pal = dialog_palette(classic_style);
    let field_style = Style::default().bg(pal.field_bg).fg(pal.field_fg);
    const LABEL: &str = " Find: ";
    // `note` qualifies the count ("3/12 (first 1 MB)"), once there is one.
    let status = bar.status();
    let note = if status.is_empty() { "" } else { note };
    let status = format!(" {status}{note} ");
    let label_width = LABEL.chars().count();
    let status_width = Span::raw(status.as_str()).width();
    let field_width = (area.width as usize).saturating_sub(label_width + status_width);

    let chars: Vec<char> = bar.field.text().chars().collect();
    let cursor = bar.field.cursor();
    // One cell to spare at the end, for the cursor after the last letter.
    let (start, end) = visible_chars(&chars, cursor, field_width.saturating_sub(1).max(1));
    let shown: String = chars[start..end].iter().collect();
    let shown_width = Span::raw(shown.as_str()).width();
    let text_style = if bar.fresh {
        look.selected
    } else {
        field_style
    };
    let line = Line::from(vec![
        Span::styled(LABEL, look.text),
        Span::styled(shown, text_style),
        Span::styled(
            " ".repeat(field_width.saturating_sub(shown_width)),
            field_style,
        ),
        Span::styled(status, look.text),
    ]);
    frame.render_widget(Paragraph::new(line).style(look.text), area);

    let before: String = chars[start..cursor.max(start)].iter().collect();
    let x = label_width + Span::raw(before.as_str()).width();
    (x < area.width as usize).then(|| ratatui::layout::Position::new(area.x + x as u16, area.y))
}

/// "Ln 3, Col 14, U+0105  Modified" on the left — plus a note like "Saved" —
/// and the main keys on the right, as room allows.
#[cfg(test)]
fn editor_status_text(editor: &Editor, width: usize) -> String {
    editor_status_line(editor, width, true, false)
}

/// The editor's status line; `focused`: whether it has the keyboard (the
/// keys it offers are its own only then); `standalone`: `pce`, which has
/// no pane for F4 to go back to.
fn editor_status_line(editor: &Editor, width: usize, focused: bool, standalone: bool) -> String {
    let cursor = editor.cursor();
    let mut left = format!(" Ln {}, Col {}", cursor.line + 1, cursor.col + 1);
    // The code of the character under the cursor, as Unicode writes it;
    // at the end of a line, the line ending's (nothing after the last line
    // of a file without one). Read from the cached layout, so a very long
    // line isn't walked again.
    let under: Vec<char> = match editor.line_layout(cursor.line).chars.get(cursor.col) {
        Some(&c) => vec![c],
        None => editor.line_ending(cursor.line).to_vec(),
    };
    if !under.is_empty() {
        left.push(',');
        for c in under {
            left.push_str(&format!(" U+{:04X}", u32::from(c)));
        }
    }
    if editor.is_modified() {
        left.push_str("  Modified");
    }
    if let Some(message) = &editor.message {
        left.push_str("  ");
        left.push_str(message);
    }
    // Longest first; the first that fits is shown. Full screen, with no
    // menu bar or F-key bar in sight, F1 and F9 lead, so it's clear where
    // help and the menu are, and F1 and the way out are the last to go. In
    // the pane the F-key bar below says all that, so only what it doesn't.
    // With something selected, Esc only lets go of it (see
    // `App::run_editor_command`), so that's what the hint says.
    let selected = editor.selection().is_some();
    let hints: &[&str] = match (editor.full_screen, editor.find.is_some(), selected) {
        // The file list has the keyboard: its keys are the F-key bar's.
        _ if !focused => &[],
        (false, true, _) => &[
            "F3 Next  Shift+F3 Previous  Enter Select ",
            "F3 Next  Enter Select ",
            "F3 Next ",
        ],
        (false, false, _) => &[
            "Ctrl+S Save  Tab List  F4 Full screen ",
            "Ctrl+S Save  Tab List ",
            "Tab List ",
        ],
        (true, true, _) => &[
            "F1 Help  F9 Menu  F3 Next  Shift+F3 Previous  Enter Select  Esc Done ",
            "F1 Help  F9 Menu  F3 Next  Enter Select  Esc Done ",
            "F1 Help  Esc Done ",
        ],
        (true, false, true) => &[
            "F1 Help  F9 Menu  Ctrl+S Save  Esc Done  F4 Pane ",
            "F1 Help  F9 Menu  Ctrl+S Save  Esc Done ",
            "F1 Help  F9 Menu  Esc Done ",
            "F1 Help  Esc Done ",
        ],
        (true, false, false) => &[
            "F1 Help  F9 Menu  Ctrl+S Save  Esc Close  F4 Pane ",
            "F1 Help  F9 Menu  Ctrl+S Save  Esc Close ",
            "F1 Help  F9 Menu  Esc Close ",
            "F1 Help  Esc Close ",
        ],
    };
    let left_width = Span::raw(left.as_str()).width();
    match hints
        .iter()
        // `pce` has no pane for F4 to go back to.
        .filter(|hint| !(standalone && hint.contains("F4")))
        .find(|hint| left_width + 2 + hint.chars().count() <= width)
    {
        Some(hint) => format!(
            "{left}{}{hint}",
            " ".repeat(width - left_width - hint.chars().count())
        ),
        None => left,
    }
}

/// Command > Show Logs: reads the tail of the log file fresh each draw
/// (simple, and the file is small enough that this is cheap) and shows as
/// many of the most recent lines as fit.
/// Command > Show Logs: the tail of the log file in a big dialog box.
fn draw_logs(frame: &mut Frame, classic_style: bool) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    // Outer padding, border, the divider and the footer row — plus the
    // menu bar and F-key bar, which stay visible around it.
    let visible_rows = frame
        .area()
        .height
        .saturating_sub(2 * OUTER_PAD_Y + 2 + 2 + 2) as usize;
    let all_lines = std::fs::read_to_string(logging::log_path()).unwrap_or_default();
    let lines: Vec<&str> = all_lines.lines().collect();
    let shown = &lines[lines.len().saturating_sub(visible_rows.max(1))..];

    let body: Vec<DialogLine> = if shown.is_empty() {
        vec![DialogLine::Text(Line::from(Span::styled(
            "(no log entries yet)",
            Style::default().fg(pal.fg),
        )))]
    } else {
        shown
            .iter()
            .map(|line| {
                DialogLine::Text(Line::from(Span::styled(*line, Style::default().fg(pal.fg))))
            })
            .collect()
    };
    // The whole footer closes the box, clicked.
    let footer = DialogLine::Clickable(
        Box::new(DialogLine::Centered(Line::from(Span::styled(
            format!(
                "Any key closes   (full log: {})",
                logging::log_path().display()
            ),
            Style::default().fg(pal.fg),
        )))),
        vec![(Some(0), DialogHit::Close)],
    );
    let title = format!("Logs \u{2014} last {} lines", shown.len());
    let min_width = frame.area().width.saturating_sub(4);
    draw_dialog_box(frame, &pal, &title, vec![body, vec![footer]], min_width)
}

const PROGRAM_NAME: &str = "Peter Commander";

/// The first year in the copyright line — the same one LICENSE carries.
const COPYRIGHT_YEAR: u16 = 2026;

/// Author names from `CARGO_PKG_AUTHORS` (`Name <email>`, several joined
/// by `:`), without the emails.
fn author_names() -> String {
    env!("CARGO_PKG_AUTHORS")
        .split(':')
        .map(|author| author.split(" <").next().unwrap_or(author).trim())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Command > About: name, version, author, license and repository, all
/// taken from Cargo.toml so they can't drift from the packaged release.
fn draw_about(frame: &mut Frame, classic_style: bool) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let centered = |s: String, bold: bool| {
        let style = if bold {
            Style::default().fg(pal.fg).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(pal.fg)
        };
        DialogLine::Centered(Line::from(Span::styled(s, style)))
    };
    let repository = env!("CARGO_PKG_REPOSITORY");
    let sections = vec![
        vec![
            centered(
                format!("{PROGRAM_NAME} {}", env!("CARGO_PKG_VERSION")),
                true,
            ),
            centered(env!("CARGO_PKG_DESCRIPTION").to_string(), false),
        ],
        vec![
            centered(format!("\u{a9} {COPYRIGHT_YEAR} {}", author_names()), false),
            centered(format!("{} License", env!("CARGO_PKG_LICENSE")), false),
            centered(
                repository
                    .strip_prefix("https://")
                    .unwrap_or(repository)
                    .to_string(),
                false,
            ),
        ],
        vec![button_row(&[("OK", true)], &pal)],
    ];
    draw_dialog_frame(frame, classic_style, "About", sections, false)
}

/// A tile whose key and label don't fit (`needs`) gets
/// columns from the tile with the most to spare, one at a time, while any
/// has some — Rename and Delete before a four-letter label keeps its blank.
fn lend_spare_columns(widths: &mut [u16], needs: &[u16]) {
    let spare = |widths: &[u16], i: usize| widths[i].saturating_sub(needs[i]);
    while let Some(short) = (0..widths.len()).find(|&i| widths[i] < needs[i]) {
        let Some(lender) = (0..widths.len())
            .filter(|&i| spare(widths, i) > 0)
            .max_by_key(|&i| spare(widths, i))
        else {
            break;
        };
        widths[lender] -= 1;
        widths[short] += 1;
    }
}

fn draw_fn_key_bar(frame: &mut Frame, area: Rect, app: &mut App) {
    // Same reasoning as draw_command_line: the 1-column indent and the
    // gaps between tiles are real painted spaces (styled with the row's
    // background), not just skipped/unshrunk area — otherwise those
    // columns show whatever was underneath instead of matching the row.
    let gap_style = if app.classic_style {
        Style::default().bg(classic::PROMPT_BG)
    } else {
        Style::default()
    };
    // Same as draw_command_line: the leading indent looks off-balance once
    // the row has its own solid background (classic mode), so skip it there.
    // Below 80 columns the tiles need every column: no indent, no gaps,
    // each key's number set straight after the label before it.
    let narrow = area.width < 80;
    let indent = if app.classic_style || narrow {
        0u16
    } else {
        1u16
    };

    // Spread the tiles evenly across the full width instead of packing them
    // to the left; on a narrow terminal the tail simply gets clipped, same
    // as before. A 1-column gap between tiles (not before F1) needs
    // reserving len-1 columns up front.
    let gaps = if narrow { 0 } else { FN_KEYS.len() as u16 - 1 };
    let usable = area.width.saturating_sub(indent + gaps);
    let base_width = usable / FN_KEYS.len() as u16;
    let remainder = (usable % FN_KEYS.len() as u16) as usize;

    // Integer division always leaves 0-9 leftover columns; rather than
    // stranding them as blank padding after the last tile, hand one extra
    // column each to the `remainder` tiles with the longest label text —
    // those already have the least slack, so widening them first keeps the
    // row looking evenly balanced instead of the growth being arbitrary.
    let mut widen_first: Vec<usize> = (0..FN_KEYS.len()).collect();
    widen_first.sort_by_key(|&i| std::cmp::Reverse(FN_KEYS[i].label.len()));
    let mut tile_widths = vec![base_width; FN_KEYS.len()];
    for &i in widen_first.iter().take(remainder) {
        tile_widths[i] += 1;
    }

    // Each key's label as shown, and whether it does anything now.
    let tiles: Vec<(&str, bool)> = FN_KEYS
        .iter()
        .map(|fn_key| {
            // While editing, each key as the editor has it: relabeled where
            // it does something else there, dimmed (like a grayed menu
            // item) where it does nothing.
            if app.editor_has_focus() {
                app.editor_fn_key(fn_key)
            } else if let Some(tile) = app.preview_fn_key(fn_key) {
                // F3 Hex/Text, and F5 Goto in hex, with the quick view's
                // keyboard.
                tile
            } else if fn_key
                .action
                .is_some_and(|action| app.ruled_out(action).is_some())
            {
                // The file list beside the editor or the quick view: what
                // that rules out (Copy and Move, whose target is the other
                // pane, covered) is dimmed as in the menu.
                (fn_key.label, false)
            } else if fn_key.action == Some(Action::View) && app.preview_f3_finds_next() {
                // F3 is Find Next in a quick view being searched.
                ("Next", true)
            } else {
                // F2, F3 and F8 in the Changes view say what they do to the row.
                let label = fn_key
                    .action
                    .and_then(|action| app.changes_fn_key_label(action))
                    .unwrap_or(fn_key.label);
                (label, true)
            }
        })
        .collect();
    {
        let needs: Vec<u16> = FN_KEYS
            .iter()
            .zip(&tiles)
            .map(|(fn_key, (label, _))| (fn_key.key.len() + label.chars().count()) as u16)
            .collect();
        lend_spare_columns(&mut tile_widths, &needs);
    }

    app.fn_key_tiles.clear();
    let mut x = area.x + indent;
    let mut spans = if indent > 0 {
        vec![Span::styled(" ", gap_style)]
    } else {
        Vec::new()
    };
    for (idx, fn_key) in FN_KEYS.iter().enumerate() {
        if idx > 0 && !narrow {
            spans.push(Span::styled(" ", gap_style));
            x += 1;
        }
        app.fn_key_tiles.push((
            Rect {
                x,
                y: area.y,
                width: tile_widths[idx],
                height: 1,
            },
            fn_key.action,
        ));
        x += tile_widths[idx];

        let (label, active) = tiles[idx];
        let (num_fg, num_bg, label_fg, label_bg) = if app.classic_style {
            (
                classic::FN_KEY_NUM_FG,
                classic::FN_KEY_NUM_BG,
                classic::FN_KEY_LABEL_FG,
                classic::FN_KEY_LABEL_BG,
            )
        } else {
            (Color::Yellow, Color::Black, Color::Black, Color::Cyan)
        };
        let (num_fg, label_fg) = match (active, app.classic_style) {
            (true, _) => (num_fg, label_fg),
            (false, true) => (classic::MENU_DISABLED_FG, classic::MENU_DISABLED_FG),
            (false, false) => (Color::DarkGray, Color::DarkGray),
        };
        let num_style = Style::default().fg(num_fg).bg(num_bg);
        spans.push(Span::styled(
            fn_key.key,
            if active {
                num_style.add_modifier(Modifier::BOLD)
            } else {
                num_style
            },
        ));
        let label_width = tile_widths[idx].saturating_sub(fn_key.key.len() as u16) as usize;
        // A label still too long for its tile is cut rather than pushing
        // the keys after it off their tiles (and off the screen).
        let label: String = label.chars().take(label_width).collect();
        spans.push(Span::styled(
            format!("{label:<label_width$}"),
            Style::default().fg(label_fg).bg(label_bg),
        ));
    }
    let bar = Paragraph::new(Line::from(spans));
    frame.render_widget(bar, area);
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn the_split_holds_each_side_to_its_minimum_and_falls_back_on_a_narrow_screen() {
        let area = Rect::new(0, 1, 81, 20);
        // 50/50 is what it always was, the odd column included.
        let equal = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area);
        assert_eq!(split_panes(area, EQUAL_SPLIT), (equal[0], equal[1]));
        let (left, right) = split_panes(area, 700);
        assert_eq!((left.width, right.x, right.width), (57, 57, 24));
        assert_eq!(split_panes(area, 1).0.width, MIN_SIDE_WIDTH);
        assert_eq!(split_panes(area, 999).1.width, MIN_SIDE_WIDTH);
        // Too narrow for both minimums: halves, whatever the split.
        let tiny = Rect::new(0, 0, 2 * MIN_SIDE_WIDTH - 1, 5);
        assert_eq!(split_panes(tiny, 900), split_panes(tiny, EQUAL_SPLIT));
        let one = Rect::new(0, 0, 1, 1);
        assert_eq!(split_panes(one, 900), split_panes(one, EQUAL_SPLIT));
        // A drag's column turns into a share that draws its border there,
        // and the middle into 50/50.
        for column in MIN_SIDE_WIDTH - 1..area.width - MIN_SIDE_WIDTH {
            let (left, _) = split_panes(area, split_at(area, column));
            assert_eq!(left.right() - 1, column);
        }
        assert_eq!(split_at(area, equal[0].right() - 1), EQUAL_SPLIT);
        assert_eq!(split_at(area, 0), split_at(area, MIN_SIDE_WIDTH - 1));
    }

    #[test]
    fn a_tiny_screen_has_no_divider_to_drag() {
        let mut app = App::new().unwrap();
        app.split = 800;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 10)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(app.split_handle, Rect::default());
        assert_eq!(app.left_pane_area.width, 15);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 10)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        // 80% would leave the right side 16 columns: held at 20.
        assert_eq!(app.left_pane_area.width, 60);
        assert_eq!(
            app.split_handle,
            Rect::new(59, app.left_pane_area.y, 2, app.left_pane_area.height)
        );
    }

    #[test]
    fn thousands_separators_are_inserted_every_3_digits() {
        assert_eq!(with_thousands_separators(0), "0");
        assert_eq!(with_thousands_separators(42), "42");
        assert_eq!(with_thousands_separators(999), "999");
        assert_eq!(with_thousands_separators(1000), "1,000");
        assert_eq!(with_thousands_separators(1_234_567), "1,234,567");
    }

    #[test]
    fn size_below_threshold_shows_a_comma_grouped_byte_count() {
        assert_eq!(format_size(0), "0");
        assert_eq!(format_size(1_234_567), "1,234,567");
        assert_eq!(format_size(SIZE_COLLAPSE_THRESHOLD - 1), "99,999,999");
    }

    #[test]
    fn size_at_or_above_threshold_collapses_to_megabytes() {
        assert_eq!(format_size(SIZE_COLLAPSE_THRESHOLD), "100 MB");
        assert_eq!(format_size(250_000_000), "250 MB");
        assert_eq!(format_size(250 * 1024 * 1024), "262 MB");
        assert_eq!(format_size(2_000_000_000), "2,000 MB");
    }

    #[test]
    fn human_bytes_counts_in_thousands() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(1000), "1.0 KB");
        assert_eq!(human_bytes(1024), "1.0 KB");
        assert_eq!(human_bytes(405_932), "405.9 KB");
        assert_eq!(human_bytes(64 * 1024), "65.5 KB");
        assert_eq!(human_bytes(999_949), "999.9 KB");
        assert_eq!(human_bytes(999_960), "1.0 MB");
        assert_eq!(human_bytes(1_500_000_000), "1.5 GB");
        assert_eq!(human_bytes(2_000_000_000_000), "2.0 TB");
        assert_eq!(human_bytes(5_000_000_000_000_000), "5000.0 TB");
    }

    #[test]
    fn short_name_is_padded_not_truncated() {
        let result = fit_name("short.txt", 10);
        assert_eq!(result, "short.txt ");
        assert_eq!(result.chars().count(), 10);
    }

    #[test]
    fn long_name_is_truncated_with_ellipsis() {
        let result = fit_name("this_is_a_very_long_filename.txt", 10);
        assert_eq!(result.chars().count(), 10);
        assert!(result.ends_with('\u{2026}'));
        assert!(result.starts_with("this_is_a"));
    }

    #[test]
    fn menu_dropdown_shadow_survives_to_final_buffer() {
        use crate::app::App;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new().unwrap();
        // Deterministic regardless of whatever's actually saved on disk —
        // App::new() loads real persisted settings, and classic_style
        // changes what color the shadow darkens to.
        app.classic_style = false;
        app.open_menu();

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let buf = terminal.backend().buffer();

        // Recompute the same area/shadow_area the real code computes, to
        // find a cell that should be shadow-only (outside the dropdown's
        // own area, inside shadow_area).
        let category = &crate::menu::MENU_BAR[0];
        let row_text_width = category
            .items
            .iter()
            .map(|action| {
                let shortcut_width = action.shortcut().map_or(0, |s| s.len() + 3);
                action.label().len() + shortcut_width
            })
            .max()
            .unwrap_or(4);
        let width = (row_text_width as u16) + 4;
        let height = category.items.len() as u16 + 2;
        let area = Rect {
            x: 1,
            y: 1,
            width,
            height,
        };
        let shadow_only_x = area.x + area.width; // one past the dropdown's right edge
        let shadow_only_y = area.y + 1;

        let cell = &buf[(shadow_only_x, shadow_only_y)];
        // Non-classic mode: the cell underneath is a named/Reset color, so
        // the shadow falls back to a flat dark gray fill.
        assert_eq!(cell.bg, Color::Rgb(30, 30, 30));
    }

    #[test]
    fn wide_panes_give_size_date_and_time_a_left_margin() {
        // Just narrow enough for none, and wide enough for one.
        let all = SIZE_COLUMN_WIDTH + DATE_PART_WIDTH + TIME_PART_WIDTH + 3;
        let narrow = all + 3 + WIDE_PANE_NAME_WIDTH - 1;
        assert_eq!(Columns::for_width(narrow as u16, u16::MAX).pad, 0);
        assert_eq!(Columns::for_width(narrow as u16 + 1, u16::MAX).pad, 1);

        let date = "20-09-26 15:57";
        let full = |pad| Columns {
            pad,
            name: 1,
            size: true,
            date: true,
            time: true,
        };
        assert_eq!(
            full(0).cells("a", "1,234", date),
            "a      1,234 20-09-26 15:57"
        );
        assert_eq!(
            full(1).cells("a", "1,234", date),
            "a       1,234  20-09-26  15:57"
        );
        // ".." has no date, and its row is as wide as the others.
        assert_eq!(
            full(1).cells("a", "", "").chars().count(),
            full(1).cells("a", "1,234", date).chars().count()
        );
    }

    #[test]
    fn narrow_panes_drop_time_then_date_then_size() {
        let date = "20-09-26 15:57";
        // (inner width, pad, size, date, time, name width)
        let cases = [
            (120, 1, true, true, true, 91),
            (49, 1, true, true, true, 20),
            (48, 0, true, true, true, 22),
            // The 80-column terminal's panes: everything, as always.
            (38, 0, true, true, true, 12),
            (37, 0, true, true, false, 17),
            (32, 0, true, true, false, 12),
            (31, 0, true, false, false, 20),
            (23, 0, true, false, false, 12),
            (22, 0, false, false, false, 22),
            (5, 0, false, false, false, 5),
        ];
        for (inner, pad, size, shows_date, time, name) in cases {
            let columns = Columns::for_width(inner, u16::MAX);
            assert_eq!(
                columns,
                Columns {
                    pad,
                    name,
                    size,
                    date: shows_date,
                    time,
                },
                "inner {inner}"
            );
            // A row fills the pane exactly, never running past it.
            let row = columns.cells(&fit_name("x", columns.name), "1", date);
            assert_eq!(row.chars().count(), inner as usize, "inner {inner}");
            // A column line in the space before each shown column.
            for x in columns.lines() {
                assert_eq!(row.chars().nth(x), Some(' '), "inner {inner}: {row:?}");
            }
            assert_eq!(
                columns.lines().len(),
                [size, shows_date, time].iter().filter(|&&c| c).count()
            );
        }
    }

    #[test]
    fn column_headers_go_with_their_columns() {
        let mut pane = Pane::new(dir_with_file("pc_ui_column_headers"), false).unwrap();
        let header = |pane: &Pane, inner| {
            let columns = Columns::for_width(inner, u16::MAX);
            let line = column_header_line(pane, columns);
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            (columns, text)
        };
        for inner in [120u16, 38, 37, 31, 22] {
            let (columns, text) = header(&pane, inner);
            // As wide as the rows, with the same column lines.
            assert_eq!(text.chars().count(), inner as usize, "{text:?}");
            for x in columns.lines() {
                assert_eq!(text.chars().nth(x), Some(' '), "{text:?}");
            }
            let words: Vec<&str> = text.split_whitespace().collect();
            let expected: &[&str] = match inner {
                120 | 38 => &["Name", "\u{2191}", "Size", "Date", "Time"],
                37 => &["Name", "\u{2191}", "Size", "Date"],
                31 => &["Name", "\u{2191}", "Size"],
                _ => &["Name", "\u{2191}"],
            };
            assert_eq!(words, expected, "inner {inner}");
        }
        // Sorted by a hidden column: the arrow moves to Name, labelled.
        pane.sort_key = SortKey::Modified;
        let arrow = if pane.sort_descending() {
            "\u{2193}"
        } else {
            "\u{2191}"
        };
        let (_, text) = header(&pane, 31);
        assert_eq!(
            text.split_whitespace().collect::<Vec<_>>(),
            ["Date", arrow, "Size"]
        );
        let (_, text) = header(&pane, 38);
        assert_eq!(
            text.split_whitespace().collect::<Vec<_>>(),
            ["Name", "Size", "Date", arrow, "Time"]
        );
        std::fs::remove_dir_all(pane.real_dir()).unwrap();
    }

    fn buffer_text(buf: &Buffer) -> String {
        let area = buf.area;
        (area.y..area.y + area.height)
            .map(|y| {
                (area.x..area.x + area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn char_vec(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    #[test]
    fn field_that_fits_shows_everything() {
        let chars = char_vec("/home/a.txt");
        assert_eq!(visible_chars(&chars, 3, 40), (0, chars.len()));
    }

    #[test]
    fn long_field_always_keeps_the_cursor_in_view() {
        let chars = char_vec(&"abcdefghij".repeat(10));
        for cursor in 0..=chars.len() {
            let (start, end) = visible_chars(&chars, cursor, 20);
            assert!(start <= cursor && cursor <= end, "{cursor}: {start}..{end}");
            assert!(end - start <= 18, "{cursor}: {start}..{end}");
        }
        assert_eq!(visible_chars(&chars, chars.len(), 20).1, chars.len());
        assert_eq!(visible_chars(&chars, 0, 20).0, 0);
    }

    #[test]
    fn wide_characters_count_as_two_cells() {
        let chars = char_vec(&"\u{65e5}".repeat(30));
        let (start, end) = visible_chars(&chars, 15, 20);
        assert!((end - start) * 2 <= 18, "{start}..{end}");
    }

    #[test]
    fn picture_shows_in_the_preview_pane_and_steps_aside_for_a_dialog() {
        use crate::app::App;
        use crate::pane::Pane;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui_image::picker::Picker;
        use std::fs;

        let dir = std::env::temp_dir().join("pc_test_preview_picture");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        image::RgbImage::from_pixel(300, 300, image::Rgb([200, 40, 40]))
            .save(dir.join("a.png"))
            .unwrap();

        let mut app = App::new().unwrap();
        app.left = Pane::new(dir.clone(), false).unwrap();
        app.active = Side::Left;
        app.left.selected = app
            .left
            .entries
            .iter()
            .position(|entry| entry.name == "a.png")
            .unwrap();
        app.quick_view = true;
        app.image_preview.set_picker(Picker::halfblocks());

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(buffer_text(terminal.backend().buffer()).contains("Loading image"));

        let start = std::time::Instant::now();
        loop {
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            if !buffer_text(terminal.backend().buffer()).contains("Loading image") {
                break;
            }
            assert!(start.elapsed().as_secs() < 10, "picture never arrived");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let has_picture = |buf: &Buffer| {
            let area = buf.area;
            (area.top()..area.bottom()).any(|y| {
                (40..area.right()).any(|x| {
                    buf[(x, y)].bg == Color::Rgb(200, 40, 40)
                        || buf[(x, y)].fg == Color::Rgb(200, 40, 40)
                })
            })
        };
        assert!(has_picture(terminal.backend().buffer()));

        app.about_open = true;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(!has_picture(terminal.backend().buffer()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shrinking_a_scrolled_listing_leaves_no_hole_at_the_bottom() {
        use crate::app::App;
        use crate::pane::Pane;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use std::fs;

        let dir = std::env::temp_dir().join("pc_test_list_hole");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for index in 0..50 {
            fs::write(dir.join(format!("f{index:02}")), "x").unwrap();
        }
        let mut app = App::new().unwrap();
        app.left = Pane::new(dir.clone(), false).unwrap();
        app.left.selected = app.left.entries.len() - 1;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let scrolled = app.left_list_state.offset();
        assert!(scrolled > 0);

        // Deleting the last file: one row less to scroll past.
        fs::remove_file(dir.join("f49")).unwrap();
        app.left.reload().unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(app.left_list_state.offset(), scrolled - 1);
        assert_eq!(app.left.selected, app.left.entries.len() - 1);

        // A listing that fits again shows from the top.
        for index in 5..49 {
            fs::remove_file(dir.join(format!("f{index:02}"))).unwrap();
        }
        app.left.reload().unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(app.left_list_state.offset(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_label_too_long_for_its_tile_borrows_from_the_most_spare() {
        // F1Help, F2Rename, F3View, F4Edit at 7 columns each.
        let mut widths = [7, 7, 7, 7];
        lend_spare_columns(&mut widths, &[6, 8, 6, 6]);
        assert_eq!(widths, [7, 8, 7, 6]);
        // Not enough anywhere: as many as there are, then cut.
        let mut widths = [6, 6];
        lend_spare_columns(&mut widths, &[8, 8]);
        assert_eq!(widths, [6, 6]);
    }

    #[test]
    fn a_narrow_screen_prompts_with_the_directory_name_alone() {
        let cwd = Path::new("/home/piotr/peter-commander");
        assert_eq!(command_prompt(cwd, 49), "/home/piotr/peter-commander> ");
        assert_eq!(command_prompt(cwd, 48), "peter-commander> ");
        assert_eq!(command_prompt(Path::new("/"), 40), "/> ");
    }

    #[test]
    fn the_status_row_goes_below_ten_rows() {
        use crate::app::App;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new().unwrap();
        app.pane_totals = true;
        app.column_headers = true;
        let rows = |app: &mut App, height: u16| {
            let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            app.pane_visible_lines
        };
        // 9 rows of pane: borders, header, status row and its line leave 4
        // (the bars go first, see `PanelLayout`).
        assert_eq!(rows(&mut app, 12), 4);
        assert_eq!(rows(&mut app, 10), 4);
        // Below that the status row goes too: 8 rows of pane, 5 listed.
        assert_eq!(rows(&mut app, 9), 5);
        assert!(app.pane_totals, "the setting stays as it was");
        assert_eq!(rows(&mut app, 10), 4);
    }

    /// The panel view on an 80-column screen `height` rows tall, over a
    /// fixed directory with column headers and the status row on.
    fn short_screen(app: &mut App, height: u16) -> Vec<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        buffer_text(terminal.backend().buffer())
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The command line's row: the cwd and `> `, which a long cwd (macOS's
    /// temp dirs) pushes off the right edge, so told by what it isn't.
    fn is_command_line(row: &str) -> bool {
        row.contains("> ")
            || (row.starts_with(' ')
                && !row.starts_with("  ")
                && !row.contains(['│', '┌', '└', '├', '─']))
    }

    fn short_screen_app(name: &str) -> (App, PathBuf) {
        let dir = crate::fs_ops::test_dir(&format!("pc_test_ui_{name}"));
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let mut app = App::new().unwrap();
        app.classic_style = false;
        app.pane_totals = true;
        app.column_headers = true;
        app.left = Pane::new(dir.clone(), false).unwrap();
        app.right = Pane::new(dir.clone(), false).unwrap();
        app.active = Side::Left;
        (app, dir)
    }

    /// Without the F-key bar, a flash message takes the bottom row all the
    /// same — the command line's, for its while — and gives it back.
    #[test]
    fn a_flash_message_on_a_short_screen_covers_the_command_line_for_its_while() {
        let (mut app, dir) = short_screen_app("flash_short");
        app.command_line = "echo".to_string();
        app.flash("Copied: /tmp/x".to_string());
        let rows = short_screen(&mut app, 10);
        assert!(rows[9].starts_with(" Copied: /tmp/x"), "{rows:#?}");
        app.expire_flash(std::time::Instant::now() + crate::app::FLASH_FOR);
        let rows = short_screen(&mut app, 10);
        assert!(
            is_command_line(&rows[9]) && rows[9].contains("echo"),
            "{rows:#?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_short_screen_gives_up_the_key_bar_then_the_menu_bar_then_the_status_row() {
        let (mut app, dir) = short_screen_app("short_tiers");
        let status = |rows: &[String]| rows.iter().any(|row| row.contains(" files, "));

        // 12: everything, as on any taller screen.
        let rows = short_screen(&mut app, 12);
        assert!(rows[0].contains("File  Options  Command"), "{rows:#?}");
        assert!(rows[11].contains("10Quit"), "{rows:#?}");
        assert!(is_command_line(&rows[10]), "{rows:#?}");
        assert!(status(&rows), "{rows:#?}");
        assert!(!app.fn_key_tiles.is_empty() && !app.menu_bar_tiles.is_empty());
        assert_eq!(app.left_pane_area, Rect::new(0, 1, 40, 9));

        // 11: no F-key bar, its row goes to the panes.
        let rows = short_screen(&mut app, 11);
        assert!(rows[0].contains("File  Options  Command"), "{rows:#?}");
        assert!(is_command_line(&rows[10]), "{rows:#?}");
        assert!(!rows.iter().any(|row| row.contains("Quit")), "{rows:#?}");
        assert!(app.fn_key_tiles.is_empty(), "nothing to click down there");
        assert_eq!(app.left_pane_area, Rect::new(0, 1, 40, 9));
        assert!(status(&rows), "{rows:#?}");

        // 10: no menu bar either; the panes start at the top.
        let rows = short_screen(&mut app, 10);
        assert!(!rows[0].contains("Options"), "{rows:#?}");
        assert!(is_command_line(&rows[9]), "{rows:#?}");
        assert!(app.menu_bar_tiles.is_empty(), "nothing to click up there");
        assert_eq!(app.left_pane_area, Rect::new(0, 0, 40, 9));
        assert!(status(&rows), "{rows:#?}");
        assert_eq!(app.pane_visible_lines, 4);

        // 9: and no status row; the listing gets its two rows.
        let rows = short_screen(&mut app, 9);
        assert!(!status(&rows), "{rows:#?}");
        assert!(is_command_line(&rows[8]), "{rows:#?}");
        assert_eq!(app.left_pane_area, Rect::new(0, 0, 40, 8));
        assert_eq!(app.pane_visible_lines, 5);

        // The quick view's text gets the same rows as the listing beside it
        // (and its header row): its status bar comes and goes with theirs.
        app.quick_view = true;
        short_screen(&mut app, 10);
        assert_eq!(app.preview_visible_lines, 5);
        short_screen(&mut app, 9);
        assert_eq!(app.preview_visible_lines, 6);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_menu_opens_over_the_panes_with_its_bar_hidden() {
        let (mut app, dir) = short_screen_app("short_menu");
        let pane_top = short_screen(&mut app, 10)[0].clone();
        app.open_menu_at(1);
        for classic_style in [true, false] {
            app.classic_style = classic_style;
            let rows = short_screen(&mut app, 10);
            assert_eq!(rows[0].trim_end(), "  File  Options  Command", "{rows:#?}");
        }
        let rows = short_screen(&mut app, 10);
        assert!(
            rows[1].contains('\u{250c}'),
            "the dropdown's top: {rows:#?}"
        );
        assert!(rows[2].contains("Settings"), "{rows:#?}");
        assert!(app.menu_bar_tiles.iter().all(|(rect, _)| rect.y == 0));
        assert_eq!(app.menu_bar_tiles.len(), 3);
        assert_eq!(app.menu_item_tiles[0].0.y, 2);
        assert!(
            is_command_line(&rows[9]),
            "the command line stays: {rows:#?}"
        );

        // Closed again, the panes have their top row back.
        app.close_menu();
        assert_eq!(short_screen(&mut app, 10)[0], pane_top);
        assert!(app.menu_bar_tiles.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn below_30_columns_there_is_no_key_bar() {
        let (mut app, dir) = short_screen_app("narrow_key_bar");
        let draw_at = |app: &mut App, width: u16| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            buffer_text(terminal.backend().buffer())
        };
        let text = draw_at(&mut app, 30);
        assert!(text.lines().nth(23).unwrap().starts_with("F1"), "{text}");
        assert!(!app.fn_key_tiles.is_empty());
        assert_eq!(app.left_pane_area.height, 21);
        let text = draw_at(&mut app, 29);
        assert!(!text.contains("F1"), "{text}");
        assert!(app.fn_key_tiles.is_empty(), "nothing to click down there");
        assert_eq!(app.left_pane_area.height, 22);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// With the menu open on its last item, a drawing at `height` keeps
    /// every item tile on the screen and the selection among them.
    fn menu_fits(app: &mut App, height: u16) {
        app.open_menu();
        app.menu_up();
        short_screen(app, height);
        let screen = Rect::new(0, 0, 80, height);
        assert!(
            app.menu_item_tiles
                .iter()
                .all(|(rect, _)| screen.union(*rect) == screen && rect.height == 1),
            "height {height}: {:?}",
            app.menu_item_tiles
        );
        if !app.menu_item_tiles.is_empty() {
            assert!(
                app.menu_item_tiles
                    .iter()
                    .any(|(_, idx)| *idx == app.menu_item),
                "height {height}"
            );
        }
    }

    #[test]
    fn any_screen_height_draws() {
        let (mut app, dir) = short_screen_app("short_sweep");
        for case in 0..4 {
            app.quick_view = case & 1 != 0;
            for height in 0..=13 {
                app.menu_open = case & 2 != 0;
                short_screen(&mut app, height);
            }
        }
        app.quick_view = false;
        app.command_line = "ls".to_string();
        for height in 0..=13 {
            short_screen(&mut app, height);
            menu_fits(&mut app, height);
            app.close_menu();
        }
        app.command_line.clear();
        app.left.select_name("a.txt");
        app.editor = Some(Editor::open(&dir.join("a.txt")).unwrap());
        for focus_mode in [false, true] {
            app.editor_focus_mode = focus_mode;
            for menu_open in [false, true] {
                for height in 0..=13 {
                    app.menu_open = menu_open;
                    short_screen(&mut app, height);
                }
            }
            for height in 0..=13 {
                menu_fits(&mut app, height);
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn below_seven_rows_the_column_headers_go() {
        let (mut app, dir) = short_screen_app("short_headers");
        // The header row, under the panes' top border.
        let headers = |rows: &[String]| rows[1].contains("Name");
        let rows = short_screen(&mut app, 7);
        assert!(headers(&rows), "{rows:#?}");
        // 6 rows of pane: borders and header leave 3.
        assert_eq!(app.pane_visible_lines, 3);
        let rows = short_screen(&mut app, 6);
        assert!(!headers(&rows), "{rows:#?}");
        // 5 rows of pane, all but the borders listed; the sort order moves
        // onto the top border, as with the headers off.
        assert_eq!(app.pane_visible_lines, 3);
        assert!(rows[0].contains("[Name"), "{rows:#?}");
        assert!(rows[1].contains(".."), "{rows:#?}");
        assert!(app.column_headers, "the setting stays as it was");
        assert!(headers(&short_screen(&mut app, 7)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn below_six_rows_the_command_line_shows_only_while_typed_on() {
        let (mut app, dir) = short_screen_app("short_command_line");
        let rows = short_screen(&mut app, 6);
        assert!(is_command_line(&rows[5]), "{rows:#?}");
        assert_eq!(app.left_pane_area, Rect::new(0, 0, 40, 5));
        assert_eq!(app.pane_visible_lines, 3);

        // 5: the panes take its row, down to the bottom border.
        let rows = short_screen(&mut app, 5);
        assert!(!rows.iter().any(|row| is_command_line(row)), "{rows:#?}");
        assert!(rows[4].starts_with('\u{2514}'), "{rows:#?}");
        assert_eq!(app.left_pane_area, Rect::new(0, 0, 40, 5));
        assert_eq!(app.pane_visible_lines, 3);

        // Typing brings it back over the panes' bottom row, and so does a
        // quick search.
        app.command_line = "ls".to_string();
        let rows = short_screen(&mut app, 5);
        assert!(is_command_line(&rows[4]), "{rows:#?}");
        assert!(!rows[4].contains('\u{2514}'), "{rows:#?}");
        assert_eq!(app.pane_visible_lines, 3);
        app.command_line.clear();
        app.quick_search = Some("a".to_string());
        let rows = short_screen(&mut app, 5);
        assert!(rows[4].contains("Quick search: a"), "{rows:#?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_menu_taller_than_the_screen_scrolls_to_the_selection() {
        let (mut app, dir) = short_screen_app("menu_scroll");
        // On a binary file (Open greyed: Enter does nothing there), for
        // more of File to be enabled than 10 rows show.
        std::fs::write(dir.join("b.dat"), b"\0\x01\x02\0").unwrap();
        app.left = Pane::new(dir.clone(), false).unwrap();
        app.left.select_name("b.dat");
        assert!(!app.action_enabled(Action::Open));
        let file_items = app.menu_bar()[0].items.len();

        // A full screen shows the whole File menu, as it always has.
        app.open_menu();
        let rows = short_screen(&mut app, 24);
        assert_eq!(app.menu_item_tiles.len(), file_items);
        assert_eq!(app.menu_item_tiles[0], (app.menu_item_tiles[0].0, 0));
        assert_eq!(app.menu_item_tiles[0].0.y, 2);
        assert!(
            !rows
                .iter()
                .any(|row| row.contains(['\u{25b2}', '\u{25bc}']))
        );

        for classic_style in [true, false] {
            app.classic_style = classic_style;
            // 10 rows: the dropdown from row 1 to the bottom, 7 items.
            app.open_menu();
            let rows = short_screen(&mut app, 10);
            assert_eq!(app.menu_item_tiles.len(), 7);
            assert_eq!(app.menu_item_tiles.last().unwrap().0.y, 8);
            // Without the grayed-out Open (a file is selected) and lines.
            assert!(rows[2].contains("Rename"), "{rows:#?}");
            assert!(rows[9].contains('\u{25bc}'), "more below: {rows:#?}");
            assert!(!rows[1].contains('\u{25b2}'), "{rows:#?}");

            // Up wraps to the last item: the menu scrolls to its end.
            app.menu_up();
            let rows = short_screen(&mut app, 10);
            assert_eq!(app.menu_item, file_items - 1);
            let (last, idx) = *app.menu_item_tiles.last().unwrap();
            assert_eq!((last.y, idx), (8, file_items - 1));
            assert!(rows[8].contains("Invert Selection"), "{rows:#?}");
            assert!(rows[1].contains('\u{25b2}'), "more above: {rows:#?}");
            assert!(!rows[9].contains('\u{25bc}'), "{rows:#?}");
            let first = app.menu_item_tiles[0].1;
            assert_eq!(first, app.menu_view[app.menu_view.len() - 7]);

            // Back up, it scrolls only once the selection passes the top.
            loop {
                app.menu_up();
                short_screen(&mut app, 10);
                if app.menu_item < first {
                    break;
                }
                assert_eq!(app.menu_item_tiles[0].1, first);
            }
            assert_eq!(app.menu_item_tiles[0].1, app.menu_item);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The open menu's item tiles, as actions.
    fn menu_tile_actions(app: &App) -> Vec<Action> {
        let items = app.menu_bar()[app.menu_category].items;
        app.menu_item_tiles
            .iter()
            .map(|&(_, idx)| items[idx])
            .collect()
    }

    fn no_scroll_marks(rows: &[String]) -> bool {
        !rows
            .iter()
            .any(|row| row.contains(['\u{25b2}', '\u{25bc}']))
    }

    #[test]
    fn a_full_screen_menu_keeps_its_separators_and_grayed_out_items() {
        let (mut app, dir) = short_screen_app("menu_full");
        for category in [0, 2] {
            app.open_menu_at(category);
            let rows = short_screen(&mut app, 24);
            let items = app.menu_bar()[category].items;
            assert_eq!(menu_tile_actions(&app), items, "{rows:#?}");
            assert!(no_scroll_marks(&rows), "{rows:#?}");
            let left = app.menu_item_tiles[0].0.x as usize - 1;
            assert!(
                rows.iter()
                    .any(|row| row.chars().nth(left) == Some('\u{251c}')),
                "{rows:#?}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_menu_a_little_too_tall_drops_its_separators() {
        let (mut app, dir) = short_screen_app("menu_no_lines");
        let items = app.menu_bar()[0].items;
        let real = items.iter().filter(|a| **a != Action::Separator).count();
        assert!(real < items.len());
        // From row 1 down: all with the frame needs `items.len() + 3` rows.
        app.open_menu();
        short_screen(&mut app, items.len() as u16 + 3);
        assert_eq!(menu_tile_actions(&app), items);
        for height in real as u16 + 3..items.len() as u16 + 3 {
            let rows = short_screen(&mut app, height);
            let shown = menu_tile_actions(&app);
            assert_eq!(shown.len(), real, "height {height}: {rows:#?}");
            assert!(!shown.contains(&Action::Separator));
            // Grayed-out items stay while they fit.
            assert!(shown.iter().any(|a| !app.action_enabled(*a)));
            assert!(no_scroll_marks(&rows), "{rows:#?}");
            assert!(
                !rows
                    .iter()
                    .any(|row| row.chars().nth(1) == Some('\u{251c}')),
                "{rows:#?}"
            );
            // The rows go one after another, under the menu bar.
            for (row, (rect, _)) in app.menu_item_tiles.iter().enumerate() {
                assert_eq!(rect.y, 2 + row as u16);
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_shorter_menu_drops_its_grayed_out_items_too() {
        let (mut app, dir) = short_screen_app("menu_no_gray");
        let items = app.menu_bar()[0].items;
        let real = items.iter().filter(|a| **a != Action::Separator).count();
        let enabled: Vec<usize> = (0..items.len())
            .filter(|&idx| app.action_enabled(items[idx]))
            .collect();
        assert!(enabled.len() < real, "something in File is grayed out");
        let height = enabled.len() as u16 + 3;
        app.open_menu();
        let rows = short_screen(&mut app, height);
        let tiles: Vec<usize> = app.menu_item_tiles.iter().map(|&(_, idx)| idx).collect();
        assert_eq!(tiles, enabled, "{rows:#?}");
        assert!(no_scroll_marks(&rows), "{rows:#?}");

        // Down goes through exactly the items shown, then wraps.
        let mut visited = vec![app.menu_item];
        for _ in 1..enabled.len() {
            app.menu_down();
            short_screen(&mut app, height);
            visited.push(app.menu_item);
            assert!(tiles.contains(&app.menu_item));
        }
        assert_eq!(visited, enabled);
        app.menu_down();
        assert_eq!(app.menu_item, enabled[0]);
        app.menu_up();
        assert_eq!(app.menu_item, *enabled.last().unwrap());

        // A row one shorter scrolls the shortened menu.
        short_screen(&mut app, height - 1);
        assert_eq!(app.menu_item_tiles.len(), enabled.len() - 1);
        assert!(
            app.menu_item_tiles
                .iter()
                .all(|&(_, idx)| enabled.contains(&idx))
        );

        // Picking an item runs that item.
        app.open_menu();
        while items[app.menu_item] != Action::MkDir {
            app.menu_down();
        }
        short_screen(&mut app, height);
        app.confirm_menu_selection().unwrap();
        assert!(!app.menu_open);
        assert!(matches!(
            app.dialog,
            Dialog::TextInput {
                kind: crate::app::TextInputKind::MkDir,
                ..
            }
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_shortened_menu_keeps_a_grayed_out_selection() {
        let items = crate::menu::MENU_BAR[0].items;
        // Too short even without the lines: only the selection is left of
        // a menu with nothing enabled.
        let view = menu_view(items, |_| false, 3, 5);
        assert_eq!(view, [3]);
        let view = menu_view(items, |a| a != Action::Separator, 6, 100);
        assert_eq!(view, (0..items.len()).collect::<Vec<_>>());
        let view = menu_view(items, |a| a != Action::Separator, 6, items.len() - 1);
        assert_eq!(view.len(), items.len() - 2, "the selected line stays");
        assert!(view.contains(&6));
    }

    #[test]
    fn both_panes_drop_a_column_together() {
        // 31 and 32 cells inside: Date fits only the wider one alone.
        let narrow = Columns::for_width(31, 31);
        let wide = Columns::for_width(32, 31);
        assert_eq!((narrow.date, wide.date), (false, false));
        assert_eq!(wide.name, narrow.name + 1);
        assert!(Columns::for_width(32, u16::MAX).date);
    }

    #[test]
    fn below_80_columns_the_key_bar_drops_its_gaps() {
        use crate::app::App;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new().unwrap();
        app.classic_style = false;
        let bar = |app: &mut App, width: u16| {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            let buf = terminal.backend().buffer();
            (0..width)
                .map(|x| buf[(x, 23)].symbol())
                .collect::<String>()
        };
        let wide = bar(&mut app, 80);
        assert!(wide.starts_with(" F1"), "{wide:?}");
        assert!(wide.trim_end().ends_with(" F10Quit"), "{wide:?}");
        let narrow = bar(&mut app, 70);
        assert!(narrow.starts_with("F1Help F2RenameF3View"), "{narrow:?}");
        assert!(narrow.contains("F8DeleteF9Menu"), "{narrow:?}");
        assert!(narrow.trim_end().ends_with("F10Quit"), "{narrow:?}");
        assert!(
            app.fn_key_tiles
                .windows(2)
                .all(|t| t[0].0.right() == t[1].0.x)
        );
    }

    #[test]
    fn no_button_is_highlighted_while_editing_the_target() {
        use crate::app::App;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new().unwrap();
        app.classic_style = false;
        let items = vec![("a.txt".to_string(), PathBuf::from("/src/a.txt"))];
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        for editing in [false, true] {
            let mut transfer =
                Transfer::new(DialogKind::Copy, items.clone(), PathBuf::from("/dest"));
            transfer.editing = editing;
            app.dialog = Dialog::Transfer(transfer);
            app.dialog_cancel_focused = false;
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();

            let buf = terminal.backend().buffer();
            let area = buf.area;
            // Only the button's own cells: the panes behind the dialog have
            // bold entries of their own on the same row.
            let has_bold_button = (area.top()..area.bottom()).any(|y| {
                let cells: Vec<_> = (area.left()..area.right()).map(|x| &buf[(x, y)]).collect();
                cells.windows(8).any(|button| {
                    let label: String = button.iter().map(|cell| cell.symbol()).collect();
                    label == "[ Copy ]" && button[0].modifier.contains(Modifier::BOLD)
                })
            });
            assert_eq!(has_bold_button, !editing);
        }
    }

    #[test]
    fn transfer_dialog_draws_target_and_overwrite_prompt_in_both_styles() {
        use crate::app::App;
        use crate::transfer::Overwrite;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use std::path::Path;

        // In the platform's own spelling, as the dialog shows it.
        let target = Path::new("/dest").join("a.txt").display().to_string();
        for classic_style in [false, true] {
            let mut app = App::new().unwrap();
            app.classic_style = classic_style;
            let items = vec![("a.txt".to_string(), PathBuf::from("/src/a.txt"))];
            let mut transfer =
                Transfer::new(DialogKind::Copy, items.clone(), PathBuf::from("/dest"));
            transfer.editing = true;
            app.dialog = Dialog::Transfer(transfer);

            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let text = buffer_text(terminal.backend().buffer());
            for expected in [
                "Copy \"a.txt\" to",
                target.as_str(),
                "[ Copy ]",
                "[ Cancel ]",
            ] {
                assert!(text.contains(expected), "missing {expected:?}:\n{text}");
            }

            if let Dialog::Transfer(transfer) = &mut app.dialog {
                transfer.overwrite = Some(Overwrite {
                    items,
                    dest_dir: Path::new("/dest").to_path_buf(),
                    conflicts: vec!["a.txt".to_string()],
                });
            }
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let text = buffer_text(terminal.backend().buffer());
            for expected in ["already exists", target.as_str(), "[ Overwrite ]"] {
                assert!(text.contains(expected), "missing {expected:?}:\n{text}");
            }
        }
    }

    /// File > Decompress on a single compressed file names the file, and
    /// a file in the way is asked about as Copy would, not "into it".
    #[test]
    fn decompress_dialog_of_a_single_compressed_file() {
        use crate::app::App;
        use crate::transfer::Overwrite;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let target = Path::new("/d").join("data.json").display().to_string();
        let mut app = App::new().unwrap();
        let items = vec![("data.json".to_string(), PathBuf::from("/d/data.json.xz"))];
        let mut transfer = Transfer::new(DialogKind::Extract, items.clone(), PathBuf::from("/d"));
        transfer.compressed = Some(crate::archive::Compressed::Xz);
        app.dialog = Dialog::Transfer(transfer);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        for expected in [
            "Decompress \"data.json.xz\" to",
            target.as_str(),
            "[ Decompress ]",
        ] {
            assert!(text.contains(expected), "missing {expected:?}:\n{text}");
        }

        if let Dialog::Transfer(transfer) = &mut app.dialog {
            transfer.overwrite = Some(Overwrite {
                items,
                dest_dir: PathBuf::from("/d"),
                conflicts: vec!["data.json".to_string()],
            });
        }
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        for expected in ["\"data.json\" already exists: overwrite", "[ Overwrite ]"] {
            assert!(text.contains(expected), "missing {expected:?}:\n{text}");
        }
        assert!(!text.contains("decompress into it"), "{text}");
    }

    #[test]
    fn author_names_drop_the_email() {
        let names = author_names();
        assert!(names.contains("Piotr \u{15a}r\u{f3}dka"), "{names}");
        assert!(!names.contains('<'), "{names}");
    }

    #[test]
    fn about_dialog_shows_version_and_author_in_both_styles() {
        use crate::app::App;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        for classic_style in [false, true] {
            let mut app = App::new().unwrap();
            app.classic_style = classic_style;
            app.about_open = true;

            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let text = buffer_text(terminal.backend().buffer());

            for expected in [
                format!("{PROGRAM_NAME} {}", env!("CARGO_PKG_VERSION")),
                author_names(),
                "MIT License".to_string(),
                "[ OK ]".to_string(),
            ] {
                assert!(text.contains(&expected), "missing {expected:?}:\n{text}");
            }
        }
    }

    #[test]
    fn help_box_keeps_its_place_on_every_page() {
        use crate::app::App;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new().unwrap();
        app.help_open = true;
        let corners: Vec<usize> = (0..HELP_PAGE_COUNT)
            .map(|page| {
                app.help_page = page;
                let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
                terminal.draw(|frame| draw(frame, &mut app)).unwrap();
                let text = buffer_text(terminal.backend().buffer());
                let row = text.lines().find(|l| l.contains("Help \u{2014}")).unwrap();
                row.chars().position(|c| c == '\u{2554}').unwrap()
            })
            .collect();
        assert!(corners.windows(2).all(|w| w[0] == w[1]), "{corners:?}");
    }

    /// The F1 box's rows (as text, the box's own cells only) on a screen
    /// `width`x`height`, every page.
    fn help_box_rows(width: u16, height: u16) -> Vec<Vec<String>> {
        use crate::app::App;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new().unwrap();
        app.help_open = true;
        (0..HELP_PAGE_COUNT)
            .map(|page| {
                app.help_page = page;
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| draw(frame, &mut app)).unwrap();
                let text = buffer_text(terminal.backend().buffer());
                let lines: Vec<&str> = text.lines().collect();
                let top = lines.iter().position(|l| l.contains('\u{2554}')).unwrap();
                let left = lines[top].chars().position(|c| c == '\u{2554}').unwrap();
                let right = lines[top].chars().position(|c| c == '\u{2557}').unwrap();
                let mut rows: Vec<String> = lines[top..]
                    .iter()
                    .map(|l| l.chars().skip(left).take(right - left + 1).collect())
                    .collect();
                // Up to the bottom border, if there is one.
                if let Some(bottom) = rows.iter().position(|row| row.starts_with('\u{255a}')) {
                    rows.truncate(bottom + 1);
                }
                rows
            })
            .collect()
    }

    /// Top border, heading, divider, …, divider, footer, bottom border.
    fn assert_whole_help_box(rows: &[String]) {
        let all = rows.join("\n");
        let bottom = rows
            .iter()
            .position(|row| row.starts_with('\u{255a}'))
            .unwrap_or_else(|| panic!("no bottom border:\n{all}"));
        assert!(rows[bottom].ends_with('\u{255d}'), "{all}");
        assert!(
            rows[0].starts_with('\u{2554}') && rows[0].contains("Help"),
            "{all}"
        );
        assert!(rows[1].contains(PROGRAM_NAME), "{all}");
        assert!(rows[2].starts_with('\u{255f}'), "{all}");
        assert!(rows[bottom - 1].contains("any other key closes"), "{all}");
        assert!(rows[bottom - 2].starts_with('\u{255f}'), "{all}");
        // Nothing else teed in between, and every row inside is walled.
        for row in &rows[3..bottom - 2] {
            assert!(
                row.starts_with('\u{2551}') && row.ends_with('\u{2551}'),
                "{all}"
            );
        }
    }

    #[test]
    fn help_keeps_its_frame_and_footer_on_short_screens() {
        for height in [24, 25, 12, 7] {
            for rows in help_box_rows(80, height) {
                assert_whole_help_box(&rows);
                assert!(rows.len() <= height as usize);
            }
        }
        // Tall enough: every line of the tallest page, nothing cut.
        let rows = &help_box_rows(80, 40)[0];
        assert_whole_help_box(rows);
        let tallest = HELP_PAGES.iter().map(|(_, l)| l.len()).max().unwrap();
        assert_eq!(rows.len(), tallest + 6);
    }

    #[test]
    fn short_screens_cut_the_middle_section_first() {
        // Fits: untouched.
        assert_eq!(fit_sections(&[1, 18, 1], 22), vec![1, 18, 1]);
        assert_eq!(fit_sections(&[1, 18, 1], 21), vec![1, 17, 1]);
        // The longest middle one gives way first, down to the next longest.
        assert_eq!(fit_sections(&[1, 3, 5, 1], 11), vec![1, 3, 3, 1]);
        assert_eq!(fit_sections(&[1, 3, 5, 1], 9), vec![1, 2, 2, 1]);
        // Two sections: the body gives way to the buttons.
        assert_eq!(fit_sections(&[10, 1], 5), vec![3, 1]);
        // An emptied section takes its divider: then the first, the last.
        assert_eq!(fit_sections(&[1, 2, 1], 3), vec![1, 0, 1]);
        assert_eq!(fit_sections(&[2, 2, 1], 2), vec![0, 0, 1]);
        assert_eq!(fit_sections(&[1, 2, 1], 0), vec![0, 0, 0]);
    }

    /// An app editing a file holding `text`, drawn on an 80x24 screen.
    fn editing_app(name: &str, text: &str) -> (App, PathBuf) {
        use crate::pane::Pane;
        let dir = crate::fs_ops::test_dir(&format!("pc_test_ui_{name}"));
        std::fs::write(dir.join("notes.txt"), text).unwrap();
        let mut app = App::new().unwrap();
        app.classic_style = false;
        app.left = Pane::new(dir.clone(), false).unwrap();
        app.active = Side::Left;
        app.left.selected = app
            .left
            .entries
            .iter()
            .position(|entry| entry.name == "notes.txt")
            .unwrap();
        app.editor = Some(Editor::open(&dir.join("notes.txt")).unwrap());
        (app, dir)
    }

    fn draw_app(app: &mut App) -> ratatui::Terminal<ratatui::backend::TestBackend> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal
    }

    fn cursor_of(terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>) -> (u16, u16) {
        use ratatui::backend::Backend;
        let position = terminal.backend_mut().get_cursor_position().unwrap();
        (position.x, position.y)
    }

    #[test]
    fn editor_shows_in_the_other_pane_with_its_cursor_and_status() {
        let (mut app, dir) = editing_app("editor_pane", "zażółć\n\tgęślą\n");
        if let Some(editor) = &mut app.editor {
            editor.apply(editor::Command::Move {
                motion: editor::Motion::Down,
                select: false,
            });
            editor.apply(editor::Command::Move {
                motion: editor::Motion::Right,
                select: false,
            });
        }
        let mut terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        let rows: Vec<&str> = text.lines().collect();
        // The listing stays on the left; the editor is the right pane.
        // A long path is cut from the left, so the file name stays in sight.
        let right_title = &rows[1][rows[1].find('\u{2510}').unwrap()..];
        assert!(right_title.contains("\u{2026}"), "{text}");
        // What the pane is, on the right of the same border.
        assert!(
            right_title.contains(&format!(
                "{}notes.txt\u{2500}Editing\u{2510}",
                std::path::MAIN_SEPARATOR
            )),
            "{text}"
        );
        assert!(rows[2].contains("\u{2502}zażółć"), "{text}");
        assert!(rows[3].contains("\u{2502}    gęślą"), "{text}");
        assert!(text.contains("Ln 2, Col 2"), "{text}");
        // In the pane the F-key bar below has help, the menu and the rest;
        // the status line only what it doesn't.
        assert!(text.contains("Tab List"), "{text}");
        assert!(
            !text.contains("F1 Help") && !text.contains("Esc Close"),
            "{text}"
        );
        assert!(text.contains("F1Help"), "the F-key bar is still there");
        assert!(text.contains("F3Next") && text.contains("F4Full"), "{text}");
        // After the tab: four cells in, on the right pane's text.
        let editor_x = app.editor_text_area.x;
        assert_eq!(cursor_of(&mut terminal), (editor_x + 4, 3));
        assert!(editor_x >= 40);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn full_screen_editor_takes_the_whole_screen_in_both_styles() {
        for classic_style in [false, true] {
            let (mut app, dir) = editing_app("editor_full", "first line\n");
            app.classic_style = classic_style;
            app.editor_focus_mode = false;
            app.editor.as_mut().unwrap().full_screen = true;
            let mut terminal = draw_app(&mut app);
            let buf = terminal.backend().buffer().clone();
            let text = buffer_text(&buf);
            let rows: Vec<&str> = text.lines().collect();
            // The menu bar stays on top, as everywhere else in the app.
            assert!(rows[0].contains("File  Edit  Options  Command"), "{text}");
            assert!(rows[1].contains("notes.txt"), "{text}");
            assert!(rows[2].starts_with("\u{2502}first line"), "{text}");
            assert!(text.contains("F1 Help  F9 Menu"), "{text}");
            assert!(text.contains("F4 Pane"), "{text}");
            assert!(!text.contains("F1Help"), "{text}");
            assert_eq!(cursor_of(&mut terminal), (1, 2));
            assert!(!app.menu_bar_tiles.is_empty(), "the bar takes clicks");
            if classic_style {
                assert_eq!(buf[(20, 10)].bg, classic::BG);
            }

            app.menu_open = true;
            app.menu_category = 1;
            let terminal = draw_app(&mut app);
            let text = buffer_text(terminal.backend().buffer());
            assert!(text.contains("Wrap Lines      [ ]"), "{text}");
            assert!(text.contains("Find..."), "{text}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn focus_mode_hides_the_menu_bar_until_it_is_called_up() {
        let (mut app, dir) = editing_app("editor_focus", "first line\n");
        app.editor_focus_mode = true;
        app.editor.as_mut().unwrap().full_screen = true;
        let mut terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        let rows: Vec<&str> = text.lines().collect();
        assert!(!rows[0].contains("Options"), "{text}");
        assert!(rows[0].contains("notes.txt"), "{text}");
        assert!(rows[1].starts_with("\u{2502}first line"), "{text}");
        // The way to the menu (and help) is still written down.
        assert!(text.contains("F1 Help  F9 Menu"), "{text}");
        assert_eq!(cursor_of(&mut terminal), (1, 1));

        // F9 brings the menu bar up over the title, with the Edit menu.
        app.menu_open = true;
        app.menu_category = 1;
        let terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.lines().next().unwrap().contains("Edit"), "{text}");
        assert!(text.contains("Wrap Lines      [ ]"), "{text}");

        // In the pane the setting changes nothing: the bar is always there.
        app.menu_open = false;
        app.editor.as_mut().unwrap().full_screen = false;
        let terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.lines().next().unwrap().contains("Options"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The open dropdown's text: the rows under the menu bar, from its
    /// left edge on.
    fn dropdown_text(app: &mut App) -> String {
        let terminal = draw_app(app);
        buffer_text(terminal.backend().buffer())
    }

    #[test]
    fn menus_follow_the_editor_opening_and_closing() {
        let (mut app, dir) = editing_app("editor_menu_switch", "x\n");
        app.editor = None;
        // Outside the editor, last on Command (the third menu).
        app.open_menu_at(2);
        assert!(dropdown_text(&mut app).contains("Sort by Name"));
        app.close_menu();
        app.run_action(Action::Edit).unwrap();
        assert!(app.editor.is_some());
        app.editor_key(
            crossterm::event::KeyCode::F(9),
            crossterm::event::KeyModifiers::NONE,
        )
        .unwrap();
        assert_eq!(app.menu_category, 0);
        let text = dropdown_text(&mut app);
        assert!(text.contains("Save") && text.contains("Close"), "{text}");
        assert!(!text.contains("Quit "), "Quit is under Command: {text}");
        assert!(
            !text.contains("Sort by Name") && !text.contains("Invert Selection"),
            "{text}"
        );

        // And back: last on the editor's Command (the fourth), then closed.
        app.close_menu();
        app.open_menu_at(3);
        let text = dropdown_text(&mut app);
        assert!(
            text.contains("Show Logs") && text.contains("Quit "),
            "{text}"
        );
        app.close_menu();
        app.run_action(Action::Close).unwrap();
        assert!(app.editor.is_none());
        app.open_menu();
        let text = dropdown_text(&mut app);
        assert!(text.contains("Invert Selection"), "{text}");
        assert!(!text.contains("Close"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The colors of the text area's cells, row by row.
    fn text_area_backgrounds(app: &mut App) -> Vec<Color> {
        let terminal = draw_app(app);
        let buf = terminal.backend().buffer().clone();
        let area = app.editor_text_area;
        (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].bg)
            .collect()
    }

    /// The text in `area` of a freshly drawn screen, row by row, without
    /// trailing spaces.
    fn rows_in(app: &mut App, area: Rect) -> Vec<String> {
        let terminal = draw_app(app);
        let text = buffer_text(terminal.backend().buffer());
        text.lines()
            .skip(area.y as usize)
            .take(area.height as usize)
            .map(|row| {
                row.chars()
                    .skip(area.x as usize)
                    .take(area.width as usize)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    /// The right pane's inside on the 80x24 screen: where the quick view
    /// shows (with the left pane active), and the editor's text.
    const RIGHT_INSIDE: Rect = Rect {
        x: 41,
        y: 2,
        width: 38,
        height: 8,
    };

    /// An app with the quick view of a file holding `text` open on the
    /// right.
    fn previewing_app(name: &str, text: &str) -> (App, PathBuf) {
        let (mut app, dir) = editing_app(name, text);
        app.editor = None;
        app.run_action(Action::View).unwrap();
        assert!(app.quick_view);
        draw_app(&mut app);
        (app, dir)
    }

    /// The right pane's bottom border (the quick view's) as drawn `width`
    /// columns wide.
    fn preview_bottom(app: &mut App, width: u16) -> String {
        let text = buffer_text(draw_sized(app, width).backend().buffer());
        let row: Vec<char> = text.lines().nth(21).unwrap().chars().collect();
        row[(width / 2) as usize..].iter().collect()
    }

    #[test]
    fn the_quick_view_says_on_its_bottom_border_what_the_text_is() {
        let (mut app, dir) = previewing_app("preview_status", "one two\nthree\n");
        // Plain panes: no status bar, the border says it.
        app.pane_totals = false;
        assert_eq!(
            preview_bottom(&mut app, 80),
            format!(
                "\u{2514}{}2 lines \u{b7} 3 words \u{b7} 14 B \u{b7} UTF-8\u{2518}",
                "\u{2500}".repeat(6)
            )
        );
        // Narrower, whole parts go from the right; the corners stay.
        let bottom = preview_bottom(&mut app, 50);
        assert!(bottom.starts_with("\u{2514}\u{2500}"), "{bottom}");
        assert!(
            bottom.ends_with("\u{2500}2 lines \u{b7} 3 words\u{2518}"),
            "{bottom}"
        );
        assert!(!bottom.contains("14"), "{bottom}");
        let bottom = preview_bottom(&mut app, 30);
        assert_eq!(
            bottom,
            format!("\u{2514}{}2 lines\u{2518}", "\u{2500}".repeat(6))
        );
        // With the find bar open it's still on the border, below the bar.
        app.preview_focus = true;
        assert!(app.open_preview_find());
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(text.lines().nth(20).unwrap().contains("Find:"), "{text}");
        assert!(text.lines().nth(21).unwrap().contains("2 lines"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn with_status_bars_the_quick_view_has_one_as_the_panes_do() {
        let (mut app, dir) = previewing_app("preview_status_bar", "one two\nthree\n");
        app.pane_totals = true;
        app.column_headers = true;
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        let rows: Vec<Vec<char>> = text.lines().map(|row| row.chars().collect()).collect();
        let right = |y: usize| rows[y][40..].iter().collect::<String>();
        // The line across, joined to the frame, as under the listing on
        // the left; the summary centred on the row below it.
        assert_eq!(
            right(19),
            format!("\u{251c}{}\u{2524}", "\u{2500}".repeat(38))
        );
        assert!(
            rows[19][..40]
                .iter()
                .collect::<String>()
                .starts_with('\u{251c}')
        );
        let summary = "2 lines \u{b7} 3 words \u{b7} 14 B \u{b7} UTF-8";
        let pad = (38 - summary.chars().count()) / 2;
        assert!(
            right(20).starts_with(&format!("\u{2502}{}{summary}", " ".repeat(pad))),
            "{text}"
        );
        assert_eq!(
            right(21),
            format!("\u{2514}{}\u{2518}", "\u{2500}".repeat(38)),
            "nothing on the border"
        );
        // Its two rows aren't the text's: scrolling goes by the rest, the
        // listing's own count of rows.
        assert_eq!(app.preview_visible_lines, 17);
        assert_eq!(
            app.preview_visible_lines,
            app.pane_visible_lines + 1,
            "the listing's, and its header row"
        );
        // With the find bar open, the bar goes above the line.
        app.preview_focus = true;
        assert!(app.open_preview_find());
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(text.lines().nth(18).unwrap().contains("Find:"), "{text}");
        assert!(text.lines().nth(20).unwrap().contains("2 lines"), "{text}");

        // Plain panes: the rows go back to the text.
        app.pane_totals = false;
        draw_app(&mut app);
        assert_eq!(app.preview_visible_lines, 19);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// On `..` the pane's totals sit centred in the text's colour, as the
    /// quick view's summary does, not in the border's at the left.
    #[test]
    fn the_totals_on_dot_dot_are_centred_in_plain_text() {
        let (mut app, dir) = short_screen_app("totals_centred");
        app.git_status = false;
        for classic_style in [false, true] {
            app.classic_style = classic_style;
            app.left.select_name("..");
            let terminal = draw_app(&mut app);
            let buf = terminal.backend().buffer();
            let totals = "1 files, 0 dirs";
            let (line, y) = row_with(buf, totals);
            let left: String = line.chars().take(40).collect();
            let inside = left.trim_matches('\u{2502}');
            let before = inside.find(totals).unwrap();
            let after = inside.len() - before - totals.len();
            assert!(before.abs_diff(after) <= 1 && before > 1, "{line}");
            let fg = if classic_style {
                classic::FILE_FG
            } else {
                Color::Reset
            };
            assert_eq!(buf[(1 + before as u16, y)].fg, fg, "{line}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_quick_view_of_a_listing_counts_it_on_its_status_bar() {
        let (mut app, dir) = previewing_app("preview_status_dir", "x");
        app.pane_totals = true;
        std::fs::create_dir(dir.join("inner")).unwrap();
        std::fs::write(dir.join("inner/a"), "a").unwrap();
        app.left.reload().unwrap();
        app.left.select_name("inner");
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(
            text.lines().nth(20).unwrap().contains("1 files, 0 dirs"),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_status_line_keeps_whole_parts_that_fit() {
        let parts = ["12 lines".to_string(), "3 words".into(), "1.0 KB".into()];
        assert_eq!(
            fit_status(&parts, 40).as_deref(),
            Some("12 lines \u{b7} 3 words \u{b7} 1.0 KB")
        );
        assert_eq!(
            fit_status(&parts, 26).as_deref(),
            Some("12 lines \u{b7} 3 words")
        );
        assert_eq!(fit_status(&parts, 8).as_deref(), Some("12 lines"));
        assert_eq!(fit_status(&parts, 7), None);
        assert_eq!(fit_status(&[], 40), None);
    }

    #[test]
    fn the_status_of_a_diff_a_cut_text_and_a_listing() {
        use crate::git_diff::DiffText;
        use crate::preview::{DirEntryPreview, TextPreview, TextStats};
        let diff = |added, removed, cut| {
            PreviewContent::Diff(std::rc::Rc::new(DiffText {
                added,
                removed,
                cut,
                ..DiffText::default()
            }))
        };
        assert_eq!(preview_status(&diff(12, 3, false)), ["+12 \u{2212}3"]);
        assert_eq!(
            preview_status(&diff(1200, 0, true)),
            ["+1,200 \u{2212}0 (first 1 MB)"]
        );
        assert!(
            preview_status(&diff(0, 0, false)).is_empty(),
            "a note says it"
        );
        let text = PreviewContent::Text(std::sync::Arc::new(TextPreview {
            lines: std::sync::Arc::new(Vec::new()),
            stats: TextStats {
                lines: 20_971,
                words: 1,
                size: None,
                cut: true,
                encoding: None,
            },
        }));
        assert_eq!(preview_status(&text), ["20,971+ lines", "1+ words"]);
        let entry = |name: &str, is_dir| DirEntryPreview {
            name: name.to_string(),
            is_dir,
        };
        let listing = PreviewContent::Directory(vec![entry("src", true), entry("a", false)]);
        assert_eq!(preview_status(&listing), ["1 files, 1 dirs"]);
        assert!(preview_status(&PreviewContent::Binary(10)).is_empty());
    }

    const LONG_TEXT: &str =
        "slowo slowo slowo slowo slowo slowo slowo slowo slowo slowo\n\tx\u{1b}\n";

    #[test]
    fn find_in_the_preview_highlights_its_matches_with_a_bar_below() {
        // Past the 1 MB the preview reads, which the counter mentions.
        let mut text = String::from("kot i kot\n");
        text.push_str(&"x".repeat(crate::preview::PREVIEW_READ_LIMIT));
        let (mut app, dir) = previewing_app("preview_find_render", &text);
        app.preview_focus = true;
        assert!(app.open_preview_find());
        for c in "kot".chars() {
            app.preview_find_key(
                crossterm::event::KeyCode::Char(c),
                crossterm::event::KeyModifiers::NONE,
            );
        }
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer().clone();
        let text = buffer_text(&buf);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        assert_eq!(buf[(x, y)].bg, SELECTION_BG, "the current match");
        assert_eq!(buf[(x + 4, y)].bg, Color::Reset);
        assert_eq!(buf[(x + 6, y)].bg, FIND_MATCH_BG, "another match");
        assert!(text.contains("Find: kot"), "{text}");
        assert!(text.contains("1/2 (first 1 MB)"), "{text}");
        assert!(text.contains("F3Next"), "F3 is Next on the bar: {text}");
        // Esc: the bar and every highlight go, and with no match on
        // screen F3 is Hex again (Shift+F3 still knows the query).
        app.preview_find_key(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        );
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer().clone();
        let text = buffer_text(&buf);
        assert!(!text.contains("Find:"), "{text}");
        assert_eq!(buf[(x, y)].bg, Color::Reset);
        assert_eq!(buf[(x + 6, y)].bg, Color::Reset);
        assert!(text.contains("F3Hex"), "{text}");
        app.preview_focus = false;
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(text.contains("F3View"), "the listing has the keys: {text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unwrapped_preview_cuts_long_lines_and_scrolls_sideways() {
        let (mut app, dir) = previewing_app("preview_nowrap", LONG_TEXT);
        app.wrap_lines = false;
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(rows[0], "slowo slowo slowo slowo slowo slowo sl");
        // A tab to the next stop and a control character as its picture,
        // as in the editor.
        assert_eq!(rows[1], "    x\u{241b}");
        assert_eq!(rows[2], "");
        // Tab on the preview, then Right: a tab stop at a time.
        app.preview_focus = true;
        app.scroll_preview_sideways(true);
        app.scroll_preview_sideways(true);
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(rows[0], "owo slowo slowo slowo slowo slowo slow");
        assert_eq!(rows[1], "");
        // No further than the longest line needs.
        for _ in 0..20 {
            app.scroll_preview_sideways(true);
        }
        assert_eq!(app.preview_scroll_x, 59 - 38);
        app.scroll_preview_sideways(false);
        assert_eq!(app.preview_scroll_x, 59 - 38 - 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wrapped_preview_breaks_lines_exactly_as_the_editor_does() {
        let (mut app, dir) = previewing_app("preview_wrap", LONG_TEXT);
        app.wrap_lines = true;
        let preview = rows_in(&mut app, RIGHT_INSIDE);
        assert!(preview[0].starts_with("slowo slowo"), "{preview:?}");
        assert!(preview[1].starts_with("slowo"), "{preview:?}");
        // Sideways scrolling is for unwrapped text only.
        app.scroll_preview_sideways(true);
        assert_eq!(app.preview_scroll_x, 0);

        app.run_action(Action::Edit).unwrap();
        let editor = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(preview[..4], editor[..4]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn line_numbers_go_down_the_left_of_the_preview_and_the_editor() {
        let mut text: String = (1..=9).map(|n| format!("t{n}\n")).collect();
        text.push_str(&"word ".repeat(12));
        let (mut app, dir) = previewing_app("line_numbers", &text);
        app.wrap_lines = true;
        assert_eq!(rows_in(&mut app, RIGHT_INSIDE)[0], "t1", "off by default");
        app.line_numbers = true;
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(rows[0], " 1 \u{2502}t1");
        assert_eq!(app.preview_visible_width, 38 - 4);
        assert_eq!(app.preview_gutter, 4);
        // A wrapped line: its number on its first row only (the line down
        // the gutter on every row), the text wrapped to the narrower width.
        app.preview_scroll = 5;
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(rows[3], " 9 \u{2502}t9");
        assert!(rows[4].starts_with("10 \u{2502}word"), "{rows:?}");
        assert!(rows[5].starts_with("   \u{2502}word"), "{rows:?}");

        // The editor: the same numbers, and its text area (where the mouse
        // measures from) right of them.
        app.run_action(Action::Edit).unwrap();
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(rows[..2], [" 1 \u{2502}t1", " 2 \u{2502}t2"]);
        let area = app.editor_text_area;
        assert_eq!(area.x, RIGHT_INSIDE.x + 4);
        assert_eq!(area.width, RIGHT_INSIDE.width - 4);
        // A click on the `1` of `t1` (the box's column 5) puts the cursor
        // before it, and the terminal's cursor is drawn there.
        let editor = app.editor.as_mut().unwrap();
        editor.click(0, (RIGHT_INSIDE.x + 5 - area.x) as usize, false);
        assert_eq!(editor.cursor(), Pos::new(0, 1));
        let mut terminal = draw_app(&mut app);
        assert_eq!(
            cursor_of(&mut terminal),
            (RIGHT_INSIDE.x + 5, RIGHT_INSIDE.y)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_short_file_numbers_two_digits_wide_with_the_line_down_to_the_bottom() {
        let (mut app, dir) = previewing_app("line_numbers_short", "a\nb\nc\n");
        app.line_numbers = true;
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(rows[..3], [" 1 \u{2502}a", " 2 \u{2502}b", " 3 \u{2502}c"]);
        assert_eq!(app.preview_gutter, 4);
        // Below the last line: blank numbers, the line on to the bottom.
        assert_eq!(rows.len(), RIGHT_INSIDE.height as usize);
        for row in &rows[3..] {
            assert_eq!(row, "   \u{2502}", "{rows:?}");
        }

        // The editor alike, down to its divider.
        app.run_action(Action::Edit).unwrap();
        draw_app(&mut app);
        let area = app.editor_text_area;
        assert_eq!(area.x, RIGHT_INSIDE.x + 4);
        let rows = rows_in(
            &mut app,
            Rect {
                x: RIGHT_INSIDE.x,
                ..area
            },
        );
        assert_eq!(rows.len(), area.height as usize);
        assert_eq!(rows[1], " 2 \u{2502}b");
        for row in &rows[4..] {
            assert_eq!(row, "   \u{2502}", "{rows:?}");
        }
        // A click on `c` still lands on it.
        let editor = app.editor.as_mut().unwrap();
        editor.click(2, (RIGHT_INSIDE.x + 4 - area.x) as usize, false);
        assert_eq!(editor.cursor(), Pos::new(2, 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_editor_marks_the_cursor_line_with_line_numbers_on() {
        let long = "word ".repeat(12);
        let (mut app, dir) = editing_app("current_line", &format!("t1\n{long}\nt3\n"));
        app.wrap_lines = true;
        app.editor.as_mut().unwrap().set_wrap(true);
        let band = |app: &mut App, row: u16| {
            let terminal = draw_app(app);
            let area = app.editor_text_area;
            let buf = terminal.backend().buffer();
            let y = area.y + row;
            (
                buf[(area.x, y)].bg,
                buf[(area.right() - 1, y)].bg,
                buf[(RIGHT_INSIDE.x + 1, y)].style(),
            )
        };
        // Off: as ever, no band, no bright number.
        assert_eq!(band(&mut app, 0).0, Color::Reset);
        app.line_numbers = true;
        let (left, right, number) = band(&mut app, 0);
        assert_eq!((left, right), (CURRENT_LINE_BG, CURRENT_LINE_BG));
        assert_eq!(number.fg, Some(Color::White));
        assert!(number.add_modifier.contains(Modifier::BOLD));
        // Other lines plain.
        let (left, _, number) = band(&mut app, 1);
        assert_eq!(left, Color::Reset);
        assert_eq!(number.fg, Some(Color::Gray));
        // A wrapped line: the band on all its rows.
        let editor = app.editor.as_mut().unwrap();
        editor.click(1, 0, false);
        assert_eq!(band(&mut app, 0).0, Color::Reset);
        assert_eq!(band(&mut app, 1).0, CURRENT_LINE_BG);
        assert_eq!(band(&mut app, 2).0, CURRENT_LINE_BG);
        assert_eq!(band(&mut app, 3).0, Color::Reset);
        let area = app.editor_text_area;
        let rows = rows_in(
            &mut app,
            Rect {
                x: RIGHT_INSIDE.x,
                ..area
            },
        );
        assert!(rows[1].starts_with(" 2 \u{2502}word"), "{rows:?}");
        assert!(rows[2].starts_with("   \u{2502}word"), "{rows:?}");
        // The selection keeps its own colour over the band.
        let editor = app.editor.as_mut().unwrap();
        editor.click(0, 0, false);
        editor.click(0, 1, true);
        let terminal = draw_app(&mut app);
        let area = app.editor_text_area;
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(area.x, area.y)].bg, SELECTION_BG);
        assert_eq!(buf[(area.x + 1, area.y)].bg, CURRENT_LINE_BG);
        // Classic: a lighter blue band, the number in its white.
        app.classic_style = true;
        let (_, right, number) = band(&mut app, 0);
        assert_eq!(right, classic::CURRENT_LINE_BG);
        assert_eq!(number.fg, Some(classic::CURRENT_LINE_NUMBER_FG));
        assert_eq!(band(&mut app, 3).0, classic::BG);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shaded_line_numbers_have_a_shade_of_their_own_down_to_the_bottom() {
        let (mut app, dir) = editing_app("shaded_gutter", "t1\nt2\nt3\n");
        app.line_numbers = true;
        app.shaded_gutter = true;
        // Gutter, cursor-line band and text: three tones apart.
        assert_ne!(GUTTER_BG, CURRENT_LINE_BG);
        assert_ne!(classic::GUTTER_BG, classic::CURRENT_LINE_BG);
        assert_ne!(classic::GUTTER_BG, classic::BG);
        for classic_style in [false, true] {
            app.classic_style = classic_style;
            let (shade, band, text_bg) = if classic_style {
                (classic::GUTTER_BG, classic::CURRENT_LINE_BG, classic::BG)
            } else {
                (GUTTER_BG, CURRENT_LINE_BG, Color::Reset)
            };
            let terminal = draw_app(&mut app);
            let area = app.editor_text_area;
            let buf = terminal.backend().buffer();
            let gutter_x = RIGHT_INSIDE.x..area.x;
            assert_eq!(gutter_x.len(), 4, "as wide as with the line");
            // Every gutter cell shaded, past the end too, and no line.
            for y in area.y..area.bottom() {
                for x in gutter_x.clone() {
                    assert_eq!(buf[(x, y)].bg, shade, "{x},{y}");
                    assert_ne!(buf[(x, y)].symbol(), "\u{2502}", "{x},{y}");
                }
            }
            // The number one space before the text.
            let row: String = (RIGHT_INSIDE.x..area.x + 2)
                .map(|x| buf[(x, area.y + 1)].symbol().to_string())
                .collect();
            assert_eq!(row, "  2 t2");
            // The cursor's line: its number bright on the shade, the band
            // on the text only; other lines the text's own background.
            let number = buf[(area.x - 2, area.y)].style();
            assert_eq!(number.bg, Some(shade));
            assert!(number.add_modifier.contains(Modifier::BOLD));
            assert_ne!(number.fg, buf[(area.x - 2, area.y + 1)].style().fg);
            assert_eq!(buf[(area.x, area.y)].bg, band);
            assert_eq!(buf[(area.x, area.y + 1)].bg, text_bg);
            assert_eq!(buf[(area.x, area.bottom() - 1)].bg, text_bg);
        }
        // The click on the text lands where it did with the line.
        app.classic_style = false;
        app.shaded_gutter = false;
        draw_app(&mut app);
        let lined = app.editor_text_area;
        app.shaded_gutter = true;
        draw_app(&mut app);
        assert_eq!(app.editor_text_area, lined);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_shaded_diff_gutter_keeps_the_readable_bands_off_it() {
        let style = diff_line_style(
            crate::git_diff::LineClass::Note,
            false,
            false,
            Style::default(),
        );
        assert_eq!(style.fg, Some(Color::Gray), "notes readable");
        let look = GutterLook {
            classic_style: false,
            shaded: true,
        };
        let spans = gutter_columns_span(&[(Some(9), 2), (Some(12), 2)], look);
        let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, "  9 12 ", "as wide as \" 9 12 \u{2502}\"");
        assert!(spans.iter().all(|span| span.style.bg == Some(GUTTER_BG)));
    }

    #[test]
    fn the_info_preset_marks_neither_side_when_its_group_is_mixed() {
        let (mut app, dir) = editing_app("info_preset_mixed", "x\n");
        app.git_available = true;
        app.run_action(Action::Settings).unwrap();
        let preset_row = |app: &mut App| {
            let text = buffer_text(draw_app(app).backend().buffer());
            let line = text.lines().find(|l| l.contains("Full info")).unwrap();
            line.to_string()
        };
        app.settings_select_left();
        assert!(preset_row(&mut app).contains("[x]----[ ] Minimum info"));
        app.settings_select_right();
        assert!(preset_row(&mut app).contains("[ ]----[x] Minimum info"));
        // A member moved on its own: both marks empty, drawn as it changes.
        app.settings_move_down();
        while !matches!(
            app.dialog,
            Dialog::Settings { selected, .. }
                if crate::app::SettingItem::ALL[selected] == crate::app::SettingItem::LineNumbers
        ) {
            app.settings_move_down();
        }
        app.settings_select_left();
        assert!(app.line_numbers);
        assert!(preset_row(&mut app).contains("[ ]----[ ] Minimum info"));
        app.settings_select_right();
        assert!(preset_row(&mut app).contains("[ ]----[x] Minimum info"));
        app.settings_cancel();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_settings_get_blank_lines_where_the_screen_has_room() {
        let (mut app, dir) = editing_app("settings_roomy", "x\n");
        app.run_action(Action::Settings).unwrap();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        let lines: Vec<&str> = text.lines().collect();
        let preset = lines.iter().position(|l| l.contains("Full info")).unwrap();
        let last = lines
            .iter()
            .position(|l| l.contains("Git diff (+/-)"))
            .unwrap();
        // Blank inside the box, whatever the panes show beside it.
        let blank = |l: &str| {
            l.trim_matches(['\u{2502}', ' '])
                .trim_matches(['\u{2551}', ' '])
                .is_empty()
        };
        // The preset's group right under it, with no blank between.
        assert_eq!(last, preset + 5, "{text}");
        assert!(blank(lines[preset - 1]) && blank(lines[last + 1]), "{text}");
        assert!(lines[last + 2].contains("\u{2500}\u{2500}"), "{text}");
        assert!(blank(lines[last + 3]), "{text}");
        assert!(lines[last + 4].contains("Numbers by a line"), "{text}");
        assert!(lines[last + 5].contains("Return immediately"), "{text}");
        app.settings_cancel();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_new_settings_and_go_to_line_fit_on_the_screen() {
        let (mut app, dir) = editing_app("settings_fit", "x\n");
        app.run_action(Action::Settings).unwrap();
        for _ in 0..crate::app::SettingItem::ALL.len() - 1 {
            app.settings_move_down();
        }
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(text.contains("Line numbers"), "{text}");
        assert!(text.contains("Readable diff"), "{text}");
        // Every switch, the preset on top, the hint and the buttons.
        for item in crate::app::SettingItem::ALL {
            assert!(text.contains(item.sides()[0].0), "{item:?}\n{text}");
        }
        assert!(text.contains("Full info") && text.contains("Minimum info"));
        assert!(
            text.contains("Esc cancel") && text.contains("Save"),
            "{text}"
        );
        let lines: Vec<&str> = text.lines().collect();
        let row = |name: &str| lines.iter().position(|l| l.contains(name)).unwrap();
        let preset = row("Full info");
        // The group under the preset, labels indented by two, switches
        // in line with the preset's.
        let group = [
            "Show column headers",
            "Show status bars",
            "Show git status",
            "Line numbers",
            "Git diff (+/-)",
        ];
        let column = |line: &str| line.find("----").unwrap();
        for (n, name) in group.iter().enumerate() {
            let line = lines[preset + 1 + n];
            assert!(line.contains(name), "{name}\n{text}");
            assert_eq!(
                line.find(name).unwrap(),
                lines[preset].find("Full info").unwrap() + 2,
                "{text}"
            );
            assert_eq!(column(line), column(lines[preset]), "{text}");
        }
        // A divider teeing into the frame, then shading first.
        let divider = preset + 1 + group.len();
        assert!(
            lines[divider].contains("\u{2500}\u{2500}\u{2500}"),
            "{text}"
        );
        assert_eq!(row("Numbers by a line"), divider + 1, "{text}");
        assert_eq!(row("Return immediately"), divider + 2, "{text}");
        assert_eq!(
            column(lines[row("Return immediately")]),
            column(lines[preset]),
            "{text}"
        );
        app.settings_cancel();
        assert!(app.request_goto_line());
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(text.contains("Go to line"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_readable_diff_has_bands_of_colour_and_no_marks() {
        use crate::git_diff::LineClass;
        let (mut app, dir) = editing_app("readable_diff", "");
        app.editor = None;
        let long = "word ".repeat(12);
        std::fs::write(dir.join("new.txt"), format!("one\n\ntwo\n{long}\n")).unwrap();
        let mut status = crate::git::parse_status(b"# branch.oid abc\0? new.txt\0");
        status.root = dir.clone();
        app.left.git.set_view(&dir, status, "");
        app.run_action(Action::GitChanges).unwrap();
        app.quick_view = true;
        app.left.readable_diff = true;
        let changes = app.left.changes.as_mut().unwrap();
        changes.selected = changes
            .rows
            .iter()
            .position(|row| row.path == "new.txt")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while matches!(
            crate::preview::build_preview(&app.left),
            PreviewContent::Loading
        ) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(
            rows[..4],
            ["\u{2500}\u{2500} line 1 \u{2500}\u{2500}", "one", "", "two"]
        );
        // Added lines, the empty one too, green right across.
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer();
        for row in 1..4 {
            let y = RIGHT_INSIDE.y + row;
            for x in [RIGHT_INSIDE.x, RIGHT_INSIDE.right() - 1] {
                assert_eq!(buf[(x, y)].bg, Color::Green, "{x},{y}");
            }
        }
        // Line numbers: the new file's only (an untracked file has no old
        // lines), blank by the separator and a wrapped line's further rows,
        // the band on the text only.
        app.line_numbers = true;
        app.wrap_lines = true;
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(
            rows[..4],
            [
                "   \u{2502}\u{2500}\u{2500} line 1 \u{2500}\u{2500}",
                " 1 \u{2502}one",
                " 2 \u{2502}",
                " 3 \u{2502}two"
            ]
        );
        assert!(rows[4].starts_with(" 4 \u{2502}word"), "{rows:?}");
        assert!(rows[5].starts_with("   \u{2502}word"), "{rows:?}");
        // At least two digits wide, even for a handful of lines.
        assert_eq!(app.preview_gutter, 4);
        assert_eq!(app.preview_visible_width, 38 - 4);
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer();
        let y = RIGHT_INSIDE.y + 1;
        assert_ne!(buf[(RIGHT_INSIDE.x, y)].bg, Color::Green);
        assert_eq!(buf[(RIGHT_INSIDE.x + 4, y)].bg, Color::Green);
        assert_eq!(buf[(RIGHT_INSIDE.right() - 1, y)].bg, Color::Green);
        // Shaded: the shade down the gutter to the bottom, the bands still
        // off it, the text where it was.
        app.shaded_gutter = true;
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(rows[1], "  1 one");
        assert_eq!(app.preview_gutter, 4);
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer();
        for y in RIGHT_INSIDE.y..RIGHT_INSIDE.bottom() {
            for x in RIGHT_INSIDE.x..RIGHT_INSIDE.x + 4 {
                assert_eq!(buf[(x, y)].bg, GUTTER_BG, "{x},{y}");
            }
        }
        assert_eq!(buf[(RIGHT_INSIDE.x + 4, y)].bg, Color::Green);
        let below = RIGHT_INSIDE.bottom() - 1;
        assert_eq!(buf[(RIGHT_INSIDE.x + 4, below)].bg, Color::Reset);
        app.shaded_gutter = false;
        // Git's own view (Ctrl+D): blank by its headers too.
        assert!(app.toggle_diff_view());
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert_eq!(rows[0], "   \u{2502}new file: new.txt");
        assert!(rows[1].starts_with("   \u{2502}@@ -0,0"), "{rows:?}");
        assert_eq!(rows[2], " 1 \u{2502}+one");
        // The thin line runs on below the last line, the numbers blank.
        assert_eq!(rows.last().unwrap(), "   \u{2502}", "{rows:?}");
        assert_eq!(rows.len(), RIGHT_INSIDE.height as usize);
        app.line_numbers = false;
        assert_eq!(rows_in(&mut app, RIGHT_INSIDE)[2], "+one", "off: none");
        assert_eq!(app.preview_gutter, 0);
        // Git's own view: coloured text, no band.
        let style = |class, readable| diff_line_style(class, readable, false, Style::default());
        assert_eq!(style(LineClass::Added, false).bg, None);
        assert_eq!(style(LineClass::Added, false).fg, Some(Color::Green));
        assert_eq!(style(LineClass::Removed, true).bg, Some(Color::Red));
        assert_eq!(style(LineClass::Separator, true).fg, Some(Color::Cyan));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_diff_numbers_its_lines_in_an_old_and_a_new_column() {
        use crate::git_diff::{gutter_cells, number_widths, numbered, parse_diff, readable};
        let text = "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n\
                    @@ -9,3 +9,4 @@ fn x\n nine\n-ten\n+TEN\n+TEN2\n eleven\n";
        let git = numbered(parse_diff(text.as_bytes(), false));
        let view = readable(&git);
        let gutters = |diff: &crate::git_diff::DiffText| -> Vec<String> {
            let widths = number_widths(diff);
            diff.numbers
                .iter()
                .map(|&(old, new)| {
                    let columns = [(old, widths.0), (new, widths.1)];
                    gutter_columns_span(&columns, GutterLook::default())
                        .map(|span| span.content.into_owned())
                        .concat()
                })
                .collect()
        };
        // Old up to 11, new up to 12: two digits each.
        assert_eq!(number_widths(&git), (2, 2));
        assert_eq!(gutter_cells((2, 2)), 7);
        assert_eq!(gutter_cells((0, 1)), 3, "a side with none has no column");
        assert_eq!(gutter_cells((0, 0)), 0);
        let blank = "      \u{2502}";
        let lines = [
            " 9  9 \u{2502}",
            "10    \u{2502}",
            "   10 \u{2502}",
            "   11 \u{2502}",
            "11 12 \u{2502}",
        ];
        let mut expected = vec![blank; 5];
        expected.extend(lines);
        assert_eq!(gutters(&git), expected, "headers and the hunk blank");
        let mut expected = vec![blank];
        expected.extend(lines);
        assert_eq!(gutters(&view), expected, "the separator blank");
        assert_eq!(number_widths(&view), (2, 2), "the same in both views");
        // The editor's single column is the same span.
        let one = |number| {
            gutter_span(number, 4, GutterLook::default())
                .map(|span| span.content.into_owned())
                .concat()
        };
        assert_eq!([one(Some(7)), one(None)], [" 7 \u{2502}", "   \u{2502}"]);
    }

    /// The line numbers read clearly, a step back from the text; the thin
    /// line after them a step further.
    #[test]
    fn line_numbers_are_readable_and_their_line_dimmer() {
        let fgs = |classic_style| {
            let look = GutterLook {
                classic_style,
                shaded: false,
            };
            gutter_span(Some(7), 4, look).map(|span| span.style.fg)
        };
        assert_eq!(fgs(false), [Some(Color::Gray), Some(Color::DarkGray)]);
        assert_eq!(
            fgs(true),
            [
                Some(classic::LINE_NUMBER_FG),
                Some(classic::LINE_NUMBER_LINE_FG)
            ]
        );
        assert_ne!(classic::LINE_NUMBER_FG, classic::FILE_FG);
        assert_ne!(classic::LINE_NUMBER_FG, classic::INACTIVE_BORDER_FG);
        // A diff's columns alike.
        let diff = gutter_columns_span(&[(Some(1), 1), (None, 1)], GutterLook::default())
            .map(|span| span.style.fg);
        assert_eq!(diff, [Some(Color::Gray), Some(Color::DarkGray)]);
    }

    #[test]
    fn wrap_lines_in_options_switches_the_open_preview_keeping_its_place() {
        let text: String = (0..30)
            .map(|n| format!("line {n} {}\n", "word ".repeat(12)))
            .collect();
        let (mut app, dir) = previewing_app("preview_toggle", &text);
        app.wrap_lines = false;
        app.preview_focus = true;
        for _ in 0..5 {
            app.scroll_preview_down();
        }
        assert!(rows_in(&mut app, RIGHT_INSIDE)[0].starts_with("line 5 "));
        app.open_menu_at(1);
        assert_eq!(app.menu_bar()[1].items[2], Action::WrapLines);
        assert!(app.action_enabled(Action::WrapLines));
        app.menu_down();
        assert_eq!(app.menu_item, 2, "past the separator");
        app.confirm_menu_selection().unwrap();
        assert!(app.wrap_lines);
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert!(rows[0].starts_with("line 5 "), "{rows:?}");
        assert!(!rows[1].starts_with("line 6 "), "now wrapped: {rows:?}");
        assert_eq!(app.menu_shortcut(Action::WrapLines), Some("[x]"));

        // Switched back in the editor, F3 shows the same again on Esc.
        app.run_action(Action::Edit).unwrap();
        app.run_action(Action::WrapLines).unwrap();
        app.run_action(Action::Close).unwrap();
        assert!(app.quick_view && !app.wrap_lines);
        let rows = rows_in(&mut app, RIGHT_INSIDE);
        assert!(rows[0].starts_with("line 5 "), "{rows:?}");
        assert!(rows[1].starts_with("line 6 "), "unwrapped again: {rows:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pane_titles_put_the_path_left_and_what_it_is_right() {
        let top = |width: u16, path: &str, label: &'static str| {
            let block =
                titled_with_label(Block::default().borders(Borders::ALL), path, label, width);
            let mut buf = Buffer::empty(Rect::new(0, 0, width, 3));
            ratatui::widgets::Widget::render(block, buf.area, &mut buf);
            buffer_text(&buf).lines().next().unwrap().to_string()
        };
        assert_eq!(
            top(30, "/home/pit/a.txt", "Preview"),
            "┌/home/pit/a.txt──────Preview┐"
        );
        // A long path gives way first, from the left, a cell short of the
        // label.
        assert_eq!(
            top(30, "/home/pit/projects/peter/notes.txt", "Editing"),
            "┌…cts/peter/notes.txt─Editing┐"
        );
        // Too narrow for both: the label goes, the file name stays.
        assert_eq!(
            top(16, "/home/pit/notes.txt", "Preview"),
            "┌…pit/notes.txt┐"
        );
        assert_eq!(top(4, "/a/b", "Preview"), "┌…b┐");
    }

    #[test]
    fn quick_view_title_is_the_path_with_preview_on_the_right() {
        let (mut app, dir) = previewing_app("preview_title", "x\n");
        let terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        let right = text.lines().nth(1).unwrap();
        let right = &right[right.find('\u{2510}').unwrap()..];
        assert!(
            right.contains(&format!("{}notes.txt\u{2500}", std::path::MAIN_SEPARATOR)),
            "{text}"
        );
        assert!(right.ends_with("Preview\u{2510}"), "{text}");
        assert!(!text.contains("Preview:"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A single compressed file's quick view says it's decompressed, and
    /// shows the text it unpacks to.
    #[test]
    fn quick_view_of_a_single_xz_says_decompressed() {
        let (mut app, dir) = editing_app("preview_title_xz", "x\n");
        app.editor = None;
        app.internal_preview = true;
        std::fs::write(
            dir.join("data.json.xz"),
            crate::archive::tests::xz_of(b"{\"unpacked\": true}\n"),
        )
        .unwrap();
        app.left.reload().unwrap();
        app.left.selected = app
            .left
            .entries
            .iter()
            .position(|entry| entry.name == "data.json.xz")
            .unwrap();
        app.run_action(Action::View).unwrap();
        let terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        let right = text.lines().nth(1).unwrap();
        let right = &right[right.find('\u{2510}').unwrap()..];
        assert!(right.contains("data.json.xz\u{2500}"), "{text}");
        assert!(right.ends_with("xz, decompressed\u{2510}"), "{text}");
        assert!(text.contains("{\"unpacked\": true}"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_f_key_bar_dims_what_does_nothing_in_the_editor() {
        for classic_style in [false, true] {
            let (mut app, dir) = editing_app("editor_fn_bar", "kot\n");
            app.classic_style = classic_style;
            let dim = if classic_style {
                classic::MENU_DISABLED_FG
            } else {
                Color::DarkGray
            };
            let label_fg = |app: &mut App, label: &str| {
                let terminal = draw_app(app);
                let buf = terminal.backend().buffer().clone();
                let row = buf.area.height - 1;
                let text: String = (0..buf.area.width)
                    .map(|x| buf[(x, row)].symbol())
                    .collect();
                let x = text
                    .find(label)
                    .unwrap_or_else(|| panic!("{label} in {text}")) as u16;
                buf[(x, row)].fg
            };
            for label in ["Copy", "Move", "MkDir", "Delete", "Next"] {
                assert_eq!(
                    label_fg(&mut app, label),
                    dim,
                    "{label}, classic {classic_style}"
                );
            }
            for label in ["Help", "Rename", "Full", "Menu"] {
                assert_ne!(
                    label_fg(&mut app, label),
                    dim,
                    "{label}, classic {classic_style}"
                );
            }
            assert!(!buffer_text(draw_app(&mut app).backend().buffer()).contains("View"));
            app.editor.as_mut().unwrap().apply(editor::Command::Find);
            assert_ne!(label_fg(&mut app, "Next"), dim, "with something to find");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn the_title_follows_a_rename_of_the_edited_file() {
        let (mut app, dir) = editing_app("editor_title_rename", "x\n");
        app.editor_key(
            crossterm::event::KeyCode::F(2),
            crossterm::event::KeyModifiers::NONE,
        )
        .unwrap();
        for _ in 0.."notes.txt".len() {
            app.dialog_field_backspace();
        }
        for c in "nowe.md".chars() {
            app.dialog_field_insert(c);
        }
        app.confirm_dialog().unwrap();
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        let title = text.lines().nth(1).unwrap();
        assert!(
            title.contains(&format!("{}nowe.md\u{2500}", std::path::MAIN_SEPARATOR)),
            "{text}"
        );
        assert!(dir.join("nowe.md").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_status_line_shows_the_code_of_the_character_under_the_cursor() {
        let path = PathBuf::from("notes.txt");
        let editor = Editor::from_bytes(path.clone(), "ąb".as_bytes()).unwrap();
        assert!(
            editor_status_text(&editor, 80).starts_with(" Ln 1, Col 1, U+0105"),
            "{}",
            editor_status_text(&editor, 80)
        );
        // At the end of a line, the line ending's codes; after the last
        // line of a file without one, none.
        let lf = Editor::from_bytes(path.clone(), b"\n").unwrap();
        let text = editor_status_text(&lf, 80);
        assert!(text.starts_with(" Ln 1, Col 1, U+000A "), "{text}");
        let crlf = Editor::from_bytes(path.clone(), b"\r\n").unwrap();
        let text = editor_status_text(&crlf, 80);
        assert!(text.starts_with(" Ln 1, Col 1, U+000D U+000A "), "{text}");
        let empty = Editor::from_bytes(path, b"").unwrap();
        let text = editor_status_text(&empty, 80);
        assert!(
            text.starts_with(" Ln 1, Col 1 ") && !text.contains("U+"),
            "{text}"
        );
    }

    #[test]
    fn the_part_with_the_keyboard_looks_it() {
        let (mut app, dir) = editing_app("editor_focus_look", "kot\n");
        app.editor
            .as_mut()
            .unwrap()
            .apply(editor::Command::SelectAll);
        let corner = |app: &mut App| {
            let terminal = draw_app(app);
            let buf = terminal.backend().buffer().clone();
            let area = app.editor_area;
            (buf[(area.x, area.y)].fg, buf[(area.x + 1, area.y + 1)].bg)
        };
        let mut terminal = draw_app(&mut app);
        assert!(terminal.backend_mut().get_cursor_position().is_ok());
        let text_area = app.editor_text_area;
        assert_eq!(corner(&mut app), (Color::Yellow, SELECTION_BG));
        let fn_bar = |app: &mut App| {
            let text = buffer_text(draw_app(app).backend().buffer());
            text.lines().last().unwrap().to_string()
        };
        assert!(fn_bar(&mut app).contains("F3Next"));
        assert!(buffer_text(draw_app(&mut app).backend().buffer()).contains("Tab List"));

        // Tab: the list's. The editor's frame and selection dim, no cursor
        // of its own, and the F-key bar is the usual one.
        app.toggle_editor_focus();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.hide_cursor().unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        use ratatui::backend::Backend;
        let cursor = terminal.backend_mut().get_cursor_position().unwrap();
        assert!(
            !text_area.contains(cursor),
            "no cursor in the text: {cursor:?}"
        );
        assert_eq!(corner(&mut app), (Color::DarkGray, Color::DarkGray));
        let bar = fn_bar(&mut app);
        assert!(bar.contains("F3View") && bar.contains("F4Edit"), "{bar}");
        // Copy and Move dimmed: their target pane is under the editor.
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer().clone();
        let row = buf.area.height - 1;
        let x = bar.find("Copy").unwrap() as u16;
        assert_eq!(buf[(x, row)].fg, Color::DarkGray);
        let x = bar.find("View").unwrap() as u16;
        assert_ne!(buf[(x, row)].fg, Color::DarkGray);
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(!text.contains("Tab List"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_untitled_editor_is_titled_so() {
        let (mut app, dir) = editing_app("editor_untitled_title", "x\n");
        app.editor = Some(Editor::untitled());
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        let title = text.lines().nth(1).unwrap();
        assert!(title.contains("\u{250c}Untitled\u{2500}"), "{text}");
        assert!(title.ends_with("Editing\u{2510}"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_editing_label_marks_unsaved_changes() {
        let (mut app, dir) = editing_app("editor_label_modified", "x\n");
        let title = |app: &mut App| {
            let terminal = draw_app(app);
            buffer_text(terminal.backend().buffer())
                .lines()
                .nth(1)
                .unwrap()
                .to_string()
        };
        assert!(title(&mut app).ends_with("Editing\u{2510}"));
        app.editor
            .as_mut()
            .unwrap()
            .apply(editor::Command::Insert('y'));
        assert!(title(&mut app).ends_with("Editing*\u{2510}"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_selection_is_yellow_in_both_palettes() {
        for classic_style in [false, true] {
            let (mut app, dir) = editing_app("editor_selection_color", "kot i kot\n");
            app.classic_style = classic_style;
            app.editor.as_mut().unwrap().apply(editor::Command::Move {
                motion: crate::editor::Motion::End,
                select: true,
            });
            let terminal = draw_app(&mut app);
            let buf = terminal.backend().buffer();
            let area = app.editor_text_area;
            let cell = &buf[(area.x, area.y)];
            assert_eq!(cell.bg, SELECTION_BG, "classic {classic_style}");
            assert_eq!(cell.fg, Color::Rgb(0, 0, 0), "classic {classic_style}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn options_keep_their_items_in_place_and_gray_out_what_does_nothing() {
        let (mut app, dir) = editing_app("options_wrap", "x\n");
        app.editor = None;
        let all = [
            Action::Settings,
            Action::Separator,
            Action::WrapLines,
            Action::HexView,
            Action::EqualPanes,
        ];
        let options = |app: &App| {
            let bar = app.menu_bar();
            let options = bar.iter().find(|c| c.title == "Options").unwrap();
            options.items.to_vec()
        };
        let enabled = |app: &App| {
            all.iter()
                .copied()
                .filter(|&a| app.action_enabled(a))
                .collect::<Vec<_>>()
        };
        // Down from Settings: past the separator and the grayed items.
        let down_from_settings = |app: &mut App| {
            app.open_menu_at(1);
            assert_eq!(app.menu_item, 0, "Settings first");
            app.menu_down();
            let action = app.menu_bar()[1].items[app.menu_item];
            app.close_menu();
            action
        };

        // Just the panes: Settings only.
        assert_eq!(options(&app), all);
        assert_eq!(enabled(&app), [Action::Settings]);
        assert_eq!(down_from_settings(&mut app), Action::Settings);
        // The quick view: Wrap Lines and Hex View for its file.
        app.run_action(Action::View).unwrap();
        assert_eq!(options(&app), all);
        assert_eq!(
            enabled(&app),
            [Action::Settings, Action::WrapLines, Action::HexView]
        );
        assert_eq!(down_from_settings(&mut app), Action::WrapLines);
        // Drawn open, every item has its click area, the separator too.
        app.open_menu_at(1);
        draw_app(&mut app);
        assert_eq!(app.menu_item_tiles.len(), all.len());
        app.close_menu();
        // The editor: Wrap Lines (in Edit as well), no Hex View.
        app.run_action(Action::Edit).unwrap();
        assert_eq!(options(&app), all);
        assert_eq!(enabled(&app), [Action::Settings, Action::WrapLines]);
        app.run_action(Action::Close).unwrap();
        app.run_action(Action::View).unwrap();
        assert!(!app.quick_view);
        assert_eq!(options(&app), all);
        assert_eq!(enabled(&app), [Action::Settings]);
        app.open_menu_at(1);
        draw_app(&mut app);
        assert_eq!(app.menu_item_tiles.len(), all.len());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_hint_says_what_esc_will_do() {
        let (mut app, dir) = editing_app("editor_esc_hint", "kot\n");
        app.editor.as_mut().unwrap().full_screen = true;
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(text.contains("Esc Close"), "{text}");
        app.editor
            .as_mut()
            .unwrap()
            .apply(editor::Command::SelectAll);
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(
            text.contains("Esc Done") && !text.contains("Esc Close"),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn closing_find_leaves_no_highlights_behind() {
        let (mut app, dir) = editing_app("editor_find_closed", "kot i kot\n");
        let find = |app: &mut App, key| app.editor.as_mut().unwrap().find_key(key);
        app.editor.as_mut().unwrap().apply(editor::Command::Find);
        for c in "kot".chars() {
            find(&mut app, editor::FindKey::Insert(c));
        }
        let backgrounds = text_area_backgrounds(&mut app);
        assert!(backgrounds.contains(&FIND_MATCH_BG));

        // Esc: neither the matches nor the selection show any more.
        find(&mut app, editor::FindKey::Close);
        let backgrounds = text_area_backgrounds(&mut app);
        assert!(
            backgrounds
                .iter()
                .all(|&bg| bg != FIND_MATCH_BG && bg != SELECTION_BG),
            "{backgrounds:?}"
        );
        assert!(!buffer_text(draw_app(&mut app).backend().buffer()).contains("Find:"));

        // Enter: the match stays selected, the other one isn't marked.
        app.editor.as_mut().unwrap().apply(editor::Command::Find);
        find(&mut app, editor::FindKey::Accept);
        let backgrounds = text_area_backgrounds(&mut app);
        assert!(backgrounds.contains(&SELECTION_BG));
        assert!(!backgrounds.contains(&FIND_MATCH_BG));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selection_and_find_matches_are_highlighted() {
        let (mut app, dir) = editing_app("editor_highlight", "kot i kot\n");
        app.editor.as_mut().unwrap().apply(editor::Command::Find);
        for c in "kot".chars() {
            app.editor
                .as_mut()
                .unwrap()
                .find_key(editor::FindKey::Insert(c));
        }
        let mut terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer().clone();
        let text = buffer_text(&buf);
        assert!(text.contains("Find: kot"), "{text}");
        assert!(text.contains("1/2"), "{text}");
        let area = app.editor_text_area;
        // The current match is the selection; the other one is yellow.
        assert_eq!(buf[(area.x, area.y)].bg, SELECTION_BG);
        assert_eq!(buf[(area.x + 4, area.y)].bg, Color::Reset);
        assert_eq!(buf[(area.x + 6, area.y)].bg, FIND_MATCH_BG);
        // The cursor is in the find bar, after "kot".
        let (x, y) = cursor_of(&mut terminal);
        assert!(y > area.y + 1, "{y}");
        assert_eq!(x, area.x + " Find: kot".len() as u16);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wrapped_lines_continue_on_the_next_row() {
        let (mut app, dir) = editing_app("editor_wrap", &"slowo ".repeat(20));
        app.editor.as_mut().unwrap().set_wrap(true);
        let terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        let area = app.editor_text_area;
        let rows: Vec<String> = text
            .lines()
            .skip(area.y as usize)
            .take(4)
            .map(|row| {
                row.chars()
                    .skip(area.x as usize)
                    .take(area.width as usize)
                    .collect()
            })
            .collect();
        assert!(rows[0].starts_with("slowo slowo"), "{rows:?}");
        assert!(rows[1].starts_with("slowo"), "{rows:?}");
        assert!(rows.iter().all(|row| !row.ends_with("slo")), "{rows:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unsaved_changes_dialog_names_the_file() {
        let (mut app, dir) = editing_app("editor_unsaved", "x");
        app.dialog = Dialog::UnsavedChanges {
            quit_after: false,
            focused: 0,
        };
        let terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        for expected in [
            "Save changes to \"notes.txt\"?",
            "[ Save ]",
            "[ Don't Save ]",
            "[ Cancel ]",
        ] {
            assert!(text.contains(expected), "missing {expected:?}:\n{text}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn f1_opens_the_editor_help_page() {
        assert_eq!(
            HELP_PAGES[crate::app::EDITOR_HELP_PAGE].0,
            "Built-in editor"
        );
    }

    #[test]
    fn exact_width_name_is_unchanged() {
        let result = fit_name("1234567890", 10);
        assert_eq!(result, "1234567890");
    }

    #[test]
    fn opaque_item_counts_as_half_done_but_never_full() {
        let progress = crate::job::Progress {
            bytes_total: 1000,
            files_total: 1,
            opaque_bytes: 1000,
            ..Default::default()
        };
        assert_eq!(job_fraction(&progress), 0.5);
        let two_items = crate::job::Progress {
            bytes_done: 500,
            bytes_total: 1000,
            files_done: 1,
            files_total: 2,
            opaque_bytes: 500,
            ..Default::default()
        };
        assert_eq!(job_fraction(&two_items), 0.75);
    }

    /// Not a check but a measurement (`cargo test --release -- --ignored
    /// --nocapture huge_line`): how long a frame takes with a 10 MB file on
    /// one line, wrapped and not, idle and right after typing a letter.
    #[test]
    #[ignore]
    fn huge_line_frame_timings() {
        let text = "abc defgh ".repeat(1024 * 1024);
        let (mut app, dir) = editing_app("editor_huge_line", &text);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        for wrap in [false, true] {
            app.editor.as_mut().unwrap().set_wrap(wrap);
            for (place, motion) in [
                ("start", editor::Motion::DocStart),
                ("end", editor::Motion::DocEnd),
            ] {
                app.editor.as_mut().unwrap().apply(editor::Command::Move {
                    motion,
                    select: false,
                });
                terminal.draw(|frame| draw(frame, &mut app)).unwrap();
                let started = std::time::Instant::now();
                for _ in 0..5 {
                    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
                }
                let idle = started.elapsed() / 5;
                let started = std::time::Instant::now();
                for _ in 0..5 {
                    app.editor
                        .as_mut()
                        .unwrap()
                        .apply(editor::Command::Insert('x'));
                    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
                }
                let typing = started.elapsed() / 5;

                let started = std::time::Instant::now();
                for _ in 0..5 {
                    app.editor.as_mut().unwrap().apply(editor::Command::Move {
                        motion: editor::Motion::Left,
                        select: false,
                    });
                    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
                }
                let moving = started.elapsed() / 5;
                println!(
                    "wrap {wrap}, cursor at {place}: idle frame {idle:?}, key + frame {typing:?}, arrow + frame {moving:?}"
                );
            }
        }
        let editor = app.editor.as_mut().unwrap();
        editor.apply(editor::Command::Find);
        let started = std::time::Instant::now();
        for c in "defg".chars() {
            editor.find_key(editor::FindKey::Insert(c));
        }
        println!("find: {:?} per letter typed", started.elapsed() / 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A pane on a scratch directory with `git status` as given, drawn
    /// `width` wide (no column headers, so the sort sits on the border).
    fn draw_git_pane(
        name: &str,
        status: &[u8],
        width: u16,
        marked: &[&str],
        classic_style: bool,
    ) -> (Buffer, PathBuf) {
        use ratatui::backend::TestBackend;
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("target")).unwrap();
        for file in ["a.rs", "new.txt", "same.rs", "x.log"] {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        let mut pane = Pane::new(dir.clone(), false).unwrap();
        pane.git
            .set_view(&dir, crate::git::parse_status(status), "");
        for name in marked {
            pane.marked.insert(name.to_string());
        }
        let look = PaneLook {
            classic_style,
            show_totals: true,
            show_headers: false,
            show_git: true,
            columns_width: u16::MAX,
        };
        // 0: wide enough for the path and the branch wherever the temp
        // directory is (long on macOS and Windows).
        let width = if width == 0 {
            dir.to_string_lossy().chars().count() as u16 + 50
        } else {
            width
        };
        let mut terminal = ratatui::Terminal::new(TestBackend::new(width, 10)).unwrap();
        let mut state = ListState::default();
        terminal
            .draw(|frame| {
                draw_pane(frame, frame.area(), &pane, true, &mut state, look);
            })
            .unwrap();
        (terminal.backend().buffer().clone(), dir)
    }

    const GIT_SAMPLE: &[u8] = b"# branch.oid abc\0# branch.head master\0# branch.ab +2 -0\0\
1 .M N... 1 1 1 a a a.rs\0? new.txt\0! target/\0! x.log\0";

    #[test]
    fn the_changes_view_lists_groups_under_headers_and_keeps_names_in_sight() {
        use ratatui::backend::TestBackend;
        let dir = std::env::temp_dir().join("pc_ui_changes");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = b"# branch.oid abc\0# branch.head master\0# branch.ab +2 -0\0\
1 M. N... 1 1 1 a a a.rs\0\
1 .M N... 1 1 1 a a very/long/directory/name/that/goes/on/file.rs\0\
2 R. N... 1 1 1 a a R100 new.rs\0old.rs\0"
            .to_vec();
        for n in 0..20 {
            bytes.extend(format!("? u{n:02}.txt\0").into_bytes());
        }
        let mut status = crate::git::parse_status(&bytes);
        status.root = dir.join("myrepo");
        let mut pane = Pane::new(dir.clone(), false).unwrap();
        pane.git.set_view(&dir, status, "");
        pane.open_changes();
        let look = PaneLook {
            classic_style: false,
            show_totals: true,
            show_headers: true,
            show_git: true,
            columns_width: u16::MAX,
        };
        let draw = |pane: &Pane| {
            let mut terminal = ratatui::Terminal::new(TestBackend::new(40, 14)).unwrap();
            let mut state = ListState::default();
            terminal
                .draw(|frame| {
                    draw_pane(frame, frame.area(), pane, true, &mut state, look);
                })
                .unwrap();
            buffer_text(terminal.backend().buffer())
        };
        let text = draw(&pane);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].contains("myrepo (master \u{2191}2)"), "{text}");
        assert!(lines[0].contains("[Git Changes]"), "{text}");
        assert!(lines[1].starts_with("\u{2502} Staged (2)"), "{text}");
        assert!(lines[2].starts_with("\u{2502} M a.rs"), "{text}");
        assert!(lines[3].contains("R old.rs \u{2192} new.rs"), "{text}");
        assert!(lines[4].contains(" Changes (1)"), "{text}");
        // A long path keeps its end.
        assert!(
            lines[5].contains(" M \u{2026}") && lines[5].contains("on/file.rs"),
            "{text}"
        );
        assert!(lines[6].contains(" Untracked (20)"), "{text}");
        assert!(lines[12].contains("master \u{2191}2 \u{b7} 2 M"), "{text}");
        // Down to the last row and back up: the first header is in sight.
        pane.move_to_bottom();
        let text = draw(&pane);
        assert!(text.contains("? u19.txt"), "{text}");
        assert!(!text.contains("Staged"), "{text}");
        pane.move_to_top();
        let text = draw(&pane);
        assert!(
            text.lines().nth(1).unwrap().contains("Staged (2)"),
            "{text}"
        );
        // The first Untracked row brings its header along.
        let first_untracked = 3;
        pane.move_to_bottom();
        draw(&pane);
        for _ in 0..first_untracked {
            pane.move_up();
        }
        pane.changes.as_mut().unwrap().selected = first_untracked;
        let text = draw(&pane);
        assert!(
            text.lines().nth(1).unwrap().contains("Untracked (20)"),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unpushed_commits_are_listed_below_and_one_is_entered_like_a_directory() {
        use crate::git::{Commit, Kind};
        use crate::git_diff::CommitFile;
        use crate::pane::CommitView;
        use ratatui::backend::TestBackend;
        let dir = std::env::temp_dir().join("pc_ui_unpushed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let commit = |short: &str, subject: &str| Commit {
            hash: format!("{short}0000"),
            short: short.into(),
            parent: Some("p".into()),
            subject: subject.into(),
        };
        // No working changes: just the commits.
        let mut status = crate::git::parse_status(
            b"# branch.oid abc\0# branch.head master\0# branch.upstream origin/master\0\
# branch.ab +2 -0\0",
        );
        status.root = dir.join("myrepo");
        status.unpushed = vec![
            commit("d1cd579", "Short one"),
            commit("8c6c905", "Colour files of similar languages alike"),
        ];
        let mut pane = Pane::new(dir.clone(), false).unwrap();
        pane.git.set_view(&dir, status, "");
        pane.open_changes();
        let look = PaneLook {
            classic_style: false,
            show_totals: true,
            show_headers: true,
            show_git: true,
            columns_width: u16::MAX,
        };
        let draw = |pane: &Pane| {
            let mut terminal = ratatui::Terminal::new(TestBackend::new(40, 10)).unwrap();
            let mut state = ListState::default();
            terminal
                .draw(|frame| {
                    draw_pane(frame, frame.area(), pane, true, &mut state, look);
                })
                .unwrap();
            buffer_text(terminal.backend().buffer())
        };
        let text = draw(&pane);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[1].starts_with("\u{2502} Unpushed (2)"), "{text}");
        assert!(
            lines[2].starts_with("\u{2502} \u{25b8} d1cd579 Short one"),
            "{text}"
        );
        // A long subject keeps its start.
        assert!(
            lines[3].starts_with("\u{2502} \u{25b8} 8c6c905 Colour files of similar la\u{2026}"),
            "{text}"
        );
        // No working changes: no "No changes" in the list (the status row
        // still says the work tree has none).
        assert_eq!(lines[4].trim_matches(['\u{2502}', ' ']), "", "{text}");
        let changes = pane.changes.as_ref().unwrap();
        assert_eq!(changes.selected_commit().unwrap().short, "d1cd579");
        assert!(changes.selected_row().is_none());

        // In it: the commit as the header, `..`, then its files.
        let file = |letter, kind, path: &str, orig: Option<&str>| CommitFile {
            path: path.into(),
            orig_path: orig.map(String::from),
            letter,
            kind,
        };
        pane.changes.as_mut().unwrap().commit = Some(CommitView::with_files(
            commit("d1cd579", "Short one"),
            vec![
                file('A', Kind::Added, "dir/b c.txt", None),
                file('R', Kind::Renamed, "new.rs", Some("old.rs")),
            ],
        ));
        let text = draw(&pane);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[1].starts_with("\u{2502} d1cd579 Short one"), "{text}");
        assert!(lines[2].starts_with("\u{2502}   .."), "{text}");
        assert!(lines[3].starts_with("\u{2502} A dir/b c.txt"), "{text}");
        assert!(
            lines[4].starts_with("\u{2502} R old.rs \u{2192} new.rs"),
            "{text}"
        );
        pane.move_to_bottom();
        let changes = pane.changes.as_ref().unwrap();
        assert_eq!(changes.selected_commit_file().unwrap().1.path, "new.rs");
        assert!(changes.selected_row().is_none() && changes.selected_commit().is_none());

        // Git's failure is said in a colour to be read; "Reading…" stays dim.
        let note_fg = |pane: &Pane| {
            let mut terminal = ratatui::Terminal::new(TestBackend::new(40, 10)).unwrap();
            let mut state = ListState::default();
            terminal
                .draw(|frame| {
                    draw_pane(frame, frame.area(), pane, true, &mut state, look);
                })
                .unwrap();
            let buf = terminal.backend().buffer().clone();
            // Under `..`: the note's first letter, after the space.
            buf[(2, 3)].fg
        };
        let view = pane.changes.as_mut().unwrap().commit.as_mut().unwrap();
        view.files = Some(Err("cannot run git: boom".into()));
        assert!(draw(&pane).contains("cannot run git: boom"));
        assert_eq!(note_fg(&pane), Color::Red);
        let view = pane.changes.as_mut().unwrap().commit.as_mut().unwrap();
        view.files = None;
        assert!(draw(&pane).contains("Reading\u{2026}"));
        assert_eq!(note_fg(&pane), Color::DarkGray);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The row (as text) holding `name`, and its cells.
    fn row_with(buf: &Buffer, name: &str) -> (String, u16) {
        let text = buffer_text(buf);
        let (y, line) = text
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(name))
            .unwrap();
        (line.to_string(), y as u16)
    }

    /// Inside an archive git has nothing to say: no markers, no `git:` row,
    /// no `git status` run — and all of it again once out.
    #[test]
    fn no_git_status_inside_an_archive() {
        use ratatui::backend::TestBackend;
        let dir = std::env::temp_dir().join("pc_ui_git_archive");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "x").unwrap();
        crate::archive::tests::zip_with(&dir.join("pack.zip"), &[("a.rs", b"x")]);
        let mut pane = Pane::new(dir.clone(), false).unwrap();
        pane.git
            .set_view(&dir, crate::git::parse_status(GIT_SAMPLE), "");
        let look = PaneLook {
            classic_style: false,
            show_totals: true,
            show_headers: false,
            show_git: true,
            columns_width: u16::MAX,
        };
        let width = dir.to_string_lossy().chars().count() as u16 + 50;
        let draw = |pane: &Pane| {
            let mut terminal = ratatui::Terminal::new(TestBackend::new(width, 10)).unwrap();
            let mut state = ListState::default();
            terminal
                .draw(|frame| {
                    draw_pane(frame, frame.area(), pane, true, &mut state, look);
                })
                .unwrap();
            buffer_text(terminal.backend().buffer())
        };
        let text = draw(&pane);
        assert!(text.contains("git: master"), "{text}");
        assert!(row_text_with(&text, "a.rs").contains(" M "), "{text}");

        let archive = crate::archive::open(&dir.join("pack.zip")).unwrap();
        pane.enter_archive(archive).unwrap();
        assert!(pane.in_archive());
        // Drawn before the next poll too.
        let text = draw(&pane);
        assert!(!text.contains("git:"), "{text}");
        assert!(!row_text_with(&text, "a.rs").contains(" M "), "{text}");
        pane.poll_git(true);
        assert!(pane.git.view.is_none());
        assert!(!pane.git.is_pending());

        // Out again: git is asked about the directory once more.
        pane.select_name("..");
        pane.enter_selected().unwrap();
        assert!(!pane.in_archive());
        pane.poll_git(true);
        assert!(pane.git.is_pending());
        // Done before the directory goes (Windows won't remove one a
        // process is in).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while pane.git.is_pending() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            pane.poll_git(true);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Without git the panes draw no git state, even one they still hold.
    #[test]
    fn no_git_status_without_git() {
        use ratatui::backend::TestBackend;
        let dir = std::env::temp_dir().join("pc_ui_git_none");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "x").unwrap();
        let mut app = App::new().unwrap();
        app.left = Pane::new(dir.clone(), false).unwrap();
        app.right = Pane::new(dir.clone(), false).unwrap();
        app.git_status = true;
        app.left
            .git
            .set_view(&dir, crate::git::parse_status(GIT_SAMPLE), "");
        let width = dir.to_string_lossy().chars().count() as u16 * 2 + 60;
        let draw = |app: &mut App| {
            let mut terminal = ratatui::Terminal::new(TestBackend::new(width, 12)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            buffer_text(terminal.backend().buffer())
        };
        let text = draw(&mut app);
        assert!(text.contains("git: master"), "{text}");
        app.git_available = false;
        let text = draw(&mut app);
        assert!(!text.contains("git:"), "{text}");
        assert!(!row_text_with(&text, "a.rs").contains(" M "), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Without git its switch is greyed out, saying why.
    #[test]
    fn the_git_status_setting_is_greyed_out_without_git() {
        use ratatui::backend::TestBackend;
        let mut app = App::new().unwrap();
        app.run_action(Action::Settings).unwrap();
        for classic_style in [false, true] {
            app.classic_style = classic_style;
            for git_available in [true, false] {
                app.git_available = git_available;
                let mut terminal = ratatui::Terminal::new(TestBackend::new(100, 30)).unwrap();
                terminal.draw(|frame| draw(frame, &mut app)).unwrap();
                let buf = terminal.backend().buffer();
                let text = buffer_text(buf);
                let (line, y) = row_with(buf, "Show git status");
                assert_eq!(line.contains("(git not found)"), !git_available, "{text}");
                let at = line.find("Show git status").unwrap();
                let x = line[..at].chars().count() as u16;
                let dim = if classic_style {
                    classic::MENU_DISABLED_FG
                } else {
                    Color::DarkGray
                };
                assert_eq!(buf[(x, y)].fg == dim, !git_available, "{text}");
            }
        }
        // Shading greyed for want of line numbers doesn't blame git.
        app.line_numbers = false;
        let mut terminal = ratatui::Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let (line, _) = row_with(terminal.backend().buffer(), "Numbers on a shade");
        assert!(!line.contains("(git not found)"), "{line}");
    }

    fn row_text_with(text: &str, name: &str) -> String {
        text.lines()
            .find(|line| line.contains(name))
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn git_markers_end_the_name_column_and_ignored_entries_dim() {
        let (buf, dir) = draw_git_pane("pc_ui_git_markers", GIT_SAMPLE, 0, &[], false);
        let text = buffer_text(&buf);
        // Rows are `..`, target, a.rs, new.txt, same.rs, x.log.
        let (a, a_y) = row_with(&buf, "a.rs ");
        let (plain, _) = row_with(&buf, "same.rs");
        let (new, new_y) = row_with(&buf, "new.txt");
        // The marker sits in the same cell on every row, just before the
        // size column, which hasn't moved for it.
        let marker_x = a.chars().position(|c| c == 'M').unwrap();
        assert_eq!(new.chars().nth(marker_x), Some('?'));
        assert_eq!(plain.chars().nth(marker_x), Some(' '));
        let inner = buf.area.width - 2;
        assert_eq!(marker_x, Columns::for_width(inner, u16::MAX).name, "{a}");
        assert_eq!(buf[(marker_x as u16, a_y)].fg, Color::Yellow);
        assert_eq!(buf[(marker_x as u16, new_y)].fg, Color::DarkGray);
        let (_, target_y) = row_with(&buf, "target");
        assert_eq!(buf[(1, target_y)].fg, Color::DarkGray);
        let (_, log_y) = row_with(&buf, "x.log");
        assert_eq!(buf[(1, log_y)].fg, Color::DarkGray);
        // The path alone on top; the branch and the repo's counts below.
        assert!(!text.lines().next().unwrap().contains("master"), "{text}");
        let status = "master \u{2191}2 \u{b7} 1 modified \u{b7} 1 untracked";
        assert!(text.contains(status), "{text}");
        // Plain text there, not the marked files' bold yellow.
        let (row, counts_y) = row_with(&buf, status);
        let x = row.chars().position(|c| c == 'm').unwrap() as u16;
        assert_eq!(buf[(x, counts_y)].fg, Color::Reset);
        assert!(!buf[(x, counts_y)].modifier.contains(Modifier::BOLD));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_cursor_row_and_marked_entries_keep_their_look() {
        // The cursor starts on `..`; marked a.rs stays yellow, marker too.
        let (buf, dir) = draw_git_pane("pc_ui_git_marked", GIT_SAMPLE, 0, &["a.rs", "x.log"], true);
        let (a, a_y) = row_with(&buf, "a.rs ");
        let marker_x = a.chars().position(|c| c == 'M').unwrap() as u16;
        assert_eq!(buf[(marker_x, a_y)].fg, MARKED_FG);
        assert_eq!(buf[(1, a_y)].fg, MARKED_FG);
        let (_, log_y) = row_with(&buf, "x.log");
        assert_eq!(buf[(1, log_y)].fg, MARKED_FG);
        let (_, dotdot_y) = row_with(&buf, "..");
        assert_eq!(buf[(1, dotdot_y)].bg, classic::HIGHLIGHT_BG);
        // Marked files: their size, not the repo's counts.
        assert!(buffer_text(&buf).contains("selected files"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_narrow_pane_shortens_the_status_row() {
        // The status row is the pane's last but one row.
        let status_row = |width: u16| {
            let (buf, dir) = draw_git_pane("pc_ui_git_narrow", GIT_SAMPLE, width, &[], false);
            let text = buffer_text(&buf);
            assert!(!text.lines().next().unwrap().contains("[master"), "{text}");
            let row = text.lines().nth(8).unwrap().to_string();
            (
                row.trim_matches(|c| c == '\u{2502}' || c == ' ')
                    .to_string(),
                dir,
            )
        };
        let (row, dir) = status_row(38);
        assert_eq!(row, "master \u{2191}2 \u{b7} 1 modified \u{b7} 1 untracked");
        assert_eq!(
            status_row(43).0,
            "git: master \u{2191}2 \u{b7} 1 modified \u{b7} 1 untracked"
        );
        assert_eq!(status_row(30).0, "master \u{2191}2 \u{b7} 1 M \u{b7} 1 ?");
        assert_eq!(status_row(20).0, "master \u{b7} 1 M \u{b7} 1 ?");
        assert_eq!(status_row(18).0, "mas\u{2026} \u{b7} 1 M \u{b7} 1 ?");
        assert_eq!(status_row(12).0, "1 M \u{b7} 1 ?");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_clean_repo_says_so_and_no_repo_changes_nothing() {
        let (buf, dir) = draw_git_pane(
            "pc_ui_git_clean",
            b"# branch.oid 8c6c90568e2642\0# branch.head (detached)\0",
            0,
            &[],
            false,
        );
        let text = buffer_text(&buf);
        assert!(text.contains("git: 8c6c905 \u{b7} No changes"), "{text}");
        assert!(!text.lines().next().unwrap().contains("8c6c905"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();

        // Without a status: rows exactly as `Columns::cells` makes them.
        let mut pane = Pane::new(dir_with_file("pc_ui_git_none"), false).unwrap();
        pane.selected = 1;
        let look = PaneLook {
            classic_style: false,
            show_totals: true,
            show_headers: false,
            show_git: true,
            columns_width: u16::MAX,
        };
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(70, 8)).unwrap();
        let mut state = ListState::default();
        terminal
            .draw(|frame| {
                draw_pane(frame, frame.area(), &pane, true, &mut state, look);
            })
            .unwrap();
        let text = buffer_text(terminal.backend().buffer());
        let entry = &pane.entries[1];
        let columns = Columns::for_width(68, u16::MAX);
        let row = columns.cells(
            &fit_name(&entry.name, columns.name),
            &format_size(entry.size),
            &format_modified(entry.modified),
        );
        assert!(text.contains(&row), "{text}");
        assert!(!text.contains("No changes"));
        std::fs::remove_dir_all(pane.real_dir()).unwrap();
    }

    fn dir_with_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f.txt"), "x").unwrap();
        dir
    }

    #[test]
    fn staging_a_conflict_with_markers_asks_in_the_normal_box() {
        use crate::git_diff::{ChangeRow, Group};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let confirm = ChangeConfirm {
            action: RowAction::Stage,
            row: ChangeRow {
                group: Group::Changes,
                path: "src/fight.rs".into(),
                orig_path: None,
                letter: 'U',
                kind: git::Kind::Conflict,
            },
            root: PathBuf::from("/r"),
            delete_kind: DialogKind::Delete,
            on_disk: true,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                draw_change_confirm_dialog(frame, false, &confirm, true);
            })
            .unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("src/fight.rs still has conflict markers."),
            "{text}"
        );
        assert!(text.contains("Mark it as resolved?"), "{text}");
        assert!(text.contains("Stage") && text.contains("Cancel"), "{text}");
    }

    #[test]
    fn the_changes_confirm_says_what_is_lost() {
        use crate::git_diff::{ChangeRow, Group};
        let confirm = |action, group, letter, kind| ChangeConfirm {
            action,
            row: ChangeRow {
                group,
                path: "src/a.rs".into(),
                orig_path: (letter == 'R').then(|| "src/old.rs".to_string()),
                letter,
                kind: git::Kind::Modified,
            },
            root: PathBuf::from("/r"),
            delete_kind: kind,
            on_disk: true,
        };
        let text = change_confirm_text(&confirm(
            RowAction::Discard,
            Group::Changes,
            'M',
            DialogKind::Trash,
        ));
        assert_eq!((text.title, text.primary), ("Discard", "Discard"));
        assert!(text.notes.iter().any(|n| n.contains("will be lost")));
        let text = change_confirm_text(&confirm(
            RowAction::DiscardStaged,
            Group::Staged,
            'M',
            DialogKind::Trash,
        ));
        assert!(text.notes.iter().any(|n| n.contains("HEAD")));
        let text = change_confirm_text(&confirm(
            RowAction::DropNew,
            Group::Staged,
            'R',
            DialogKind::Trash,
        ));
        assert_eq!(text.primary, "Trash");
        assert!(text.notes.iter().any(|n| n.contains("src/old.rs")));
        let text = change_confirm_text(&confirm(
            RowAction::DeleteUntracked,
            Group::Untracked,
            '?',
            DialogKind::Delete,
        ));
        assert_eq!(text.lead, "Permanently delete the untracked file");
    }

    /// The quick view of `a.bin` (holding `bytes`) on the right, in the
    /// classic palette, with its keyboard.
    fn hex_previewing_app(name: &str, bytes: &[u8]) -> (App, PathBuf) {
        use crate::pane::Pane;
        let dir = crate::fs_ops::test_dir(&format!("pc_test_ui_{name}"));
        std::fs::write(dir.join("a.bin"), bytes).unwrap();
        let mut app = App::new().unwrap();
        app.classic_style = true;
        app.left = Pane::new(dir.clone(), false).unwrap();
        app.active = Side::Left;
        app.left.selected = app
            .left
            .entries
            .iter()
            .position(|entry| entry.name == "a.bin")
            .unwrap();
        app.run_action(Action::View).unwrap();
        app.sync_preview_scroll();
        app.preview_focus = true;
        (app, dir)
    }

    fn draw_sized(app: &mut App, width: u16) -> ratatui::Terminal<ratatui::backend::TestBackend> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal
    }

    #[test]
    fn the_hex_view_says_where_it_is_on_the_status_bar() {
        let bytes: Vec<u8> = (0u8..=255).cycle().take(316).collect();
        let (mut app, dir) = hex_previewing_app("hex_status_bar", &bytes);
        app.pane_totals = true;
        let readout = |app: &mut App| {
            let text = buffer_text(draw_app(app).backend().buffer());
            let row: String = text.lines().nth(20).unwrap().chars().skip(41).collect();
            let border: String = text.lines().nth(21).unwrap().chars().skip(40).collect();
            assert!(!border.contains("0x"), "nothing on the border: {text}");
            row.trim_end_matches('\u{2502}').trim().to_string()
        };
        // 17 rows of 8 bytes above the bar: 136 of the 316.
        assert_eq!(readout(&mut app), "0x0 / 316 B  43%");
        assert_eq!(app.preview_visible_lines, 17);
        // A page is the 17 rows shown.
        app.scroll_preview_page_down();
        assert_eq!(app.preview_hex_top, 136);
        assert_eq!(readout(&mut app), "0x88 / 316 B  86%");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_binary_file_is_drawn_as_hex_in_the_classic_palette() {
        let mut bytes = b"Hello World\n\0\0\0\0".to_vec();
        bytes.extend((0u8..=255).cycle().take(300));
        let (mut app, dir) = hex_previewing_app("hex_draw", &bytes);
        // Plain panes: where it is goes on the bottom border.
        app.pane_totals = false;
        // 80 columns: 38 cells inside, 8 bytes a row and no characters.
        assert_eq!(
            &rows_in(&mut app, RIGHT_INSIDE)[..3],
            [
                "00000000  48 65 6C 6C 6F 20 57 6F",
                "00000008  72 6C 64 0A 00 00 00 00",
                "00000010  00 01 02 03 04 05 06 07",
            ]
        );
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer().clone();
        let text = buffer_text(&buf);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        assert_eq!(buf[(x, y)].fg, classic::INACTIVE_BORDER_FG, "the offset");
        assert_eq!(buf[(x + 10, y)].fg, classic::FILE_FG, "a byte");
        assert_eq!(buf[(x + 22, y + 1)].fg, classic::INACTIVE_BORDER_FG, "00");
        assert_eq!(buf[(x, y)].bg, classic::BG);
        let top = text.lines().nth(1).unwrap();
        assert!(top.trim_end().ends_with("Hex\u{2510}"), "{top}");
        // 19 rows of 8 shown: 152 of the 316 bytes.
        let bottom = text.lines().nth(21).unwrap();
        assert!(bottom.ends_with("0x0 / 316 B  48%\u{2518}"), "{text}");
        let bar = text.lines().last().unwrap();
        assert!(
            bar.contains("3Text") && bar.contains("4Edit") && bar.contains("5Goto"),
            "{bar}"
        );

        // Down a row: the position follows.
        app.scroll_preview_down();
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        let bottom = text.lines().nth(21).unwrap();
        assert!(bottom.ends_with("0x8 / 316 B  50%\u{2518}"), "{bottom}");

        // Wide: 16 bytes a row, and the characters in CP437, white.
        let terminal = draw_sized(&mut app, 160);
        let buf = terminal.backend().buffer().clone();
        let text = buffer_text(&buf);
        let row = text.lines().nth(2).unwrap();
        assert!(
            row.contains(
                "00000000  48 65 6C 6C 6F 20 57 6F  72 6C 64 0A 00 00 00 00  Hello World\u{25d9}"
            ),
            "the same byte at the top, from its row's start: {row}"
        );
        let x = row.chars().position(|c| c == 'H').unwrap() as u16;
        assert_eq!(buf[(x, 2)].fg, classic::DIR_FG);
        assert_eq!(
            buf[(x + 11, 2)].fg,
            classic::INACTIVE_BORDER_FG,
            "\\n's glyph"
        );

        // F3: a binary file has no text to show, so it stays hex. F4
        // stays Edit.
        assert!(app.press_preview_fn_key(Some(Action::View)));
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(!text.contains("<Binary file>"), "{text}");
        let bar = text.lines().last().unwrap();
        assert!(bar.contains("3Text") && bar.contains("4Edit"), "{bar}");
        // Where it was (a row down), not back at the top.
        assert!(rows_in(&mut app, RIGHT_INSIDE)[0].starts_with("00000008  72"));

        // F5: Goto's window, framed as the others are.
        assert!(app.press_preview_fn_key(Some(Action::Copy)));
        let text = buffer_text(draw_app(&mut app).backend().buffer());
        assert!(text.contains(" Goto "), "{text}");
        assert!(
            text.contains("Offset: 0x1A40, 1A40h, 6720 or 50%"),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_hex_view_in_terminal_colors() {
        let (mut app, dir) = hex_previewing_app("hex_terminal", b"A\0");
        app.classic_style = false;
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer().clone();
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        assert_eq!(buf[(x, y)].fg, Color::DarkGray);
        assert_eq!(buf[(x + 10, y)].fg, Color::Reset);
        assert_eq!(buf[(x + 13, y)].fg, Color::DarkGray);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The quick view of `file`, holding `text`, in the right pane.
    fn previewing_file(name: &str, file: &str, text: &str) -> (App, PathBuf) {
        use crate::pane::Pane;
        let dir = crate::fs_ops::test_dir(&format!("pc_test_ui_{name}"));
        std::fs::write(dir.join(file), text).unwrap();
        let mut app = App::new().unwrap();
        app.classic_style = false;
        app.syntax_highlight = true;
        app.wrap_lines = false;
        app.left = Pane::new(dir.clone(), false).unwrap();
        app.active = Side::Left;
        app.left.selected = app
            .left
            .entries
            .iter()
            .position(|entry| entry.name == file)
            .unwrap();
        app.run_action(Action::View).unwrap();
        app.sync_preview_scroll();
        (app, dir)
    }

    /// The screen once the syntax colours of what's shown have come, as
    /// the main loop gets them: drawn again while they're coming.
    fn settled_colours(app: &mut App) -> Buffer {
        for _ in 0..1000 {
            draw_app(app);
            if !app.reading_in_background() {
                return draw_app(app).backend().buffer().clone();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the colours never came");
    }

    const RUST_TEXT: &str = "fn main() {\n    let s = \"kot\"; // kot\n}\n";

    #[cfg(feature = "syntax")]
    #[test]
    fn a_rust_preview_gets_its_syntax_colours() {
        let (mut app, dir) = previewing_file("syntax_rust", "main.rs", RUST_TEXT);
        let buf = settled_colours(&mut app);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        assert_eq!(buf[(x, y)].symbol(), "f");
        assert_eq!(buf[(x, y)].fg, Color::Yellow, "fn");
        assert_eq!(buf[(x + 3, y)].fg, Color::Reset, "main");
        assert!(buf[(x + 3, y)].modifier.contains(Modifier::BOLD), "main");
        assert_eq!(buf[(x + 4, y + 1)].fg, Color::Yellow, "let");
        assert_eq!(buf[(x + 8, y + 1)].fg, Color::Reset, "s");
        assert_eq!(buf[(x + 12, y + 1)].fg, Color::Green, "the string");
        assert_eq!(buf[(x + 19, y + 1)].fg, Color::Gray, "the comment");
        assert!(buf[(x + 19, y + 1)].modifier.contains(Modifier::ITALIC));
        assert!(!crate::syntax::is_pending());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file just opened shows coloured from its very first frame — F3,
    /// F4 from the quick view, and back to the quick view on closing the
    /// editor — never plain for a moment while the worker gets going.
    #[cfg(feature = "syntax")]
    #[test]
    fn the_first_frame_already_has_syntax_colours() {
        let (mut app, dir) = previewing_file("syntax_first_frame", "main.rs", RUST_TEXT);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        let first_frame = |app: &mut App| draw_app(app).backend().buffer()[(x, y)].clone();
        let cell = first_frame(&mut app);
        assert_eq!((cell.symbol(), cell.fg), ("f", Color::Yellow), "F3");

        app.run_action(Action::Edit).unwrap();
        app.sync_preview_scroll();
        assert!(app.editor.is_some());
        let cell = first_frame(&mut app);
        assert_eq!((cell.symbol(), cell.fg), ("f", Color::Yellow), "F4");

        app.run_action(Action::Close).unwrap();
        app.sync_preview_scroll();
        assert!(app.editor.is_none() && app.quick_view);
        let cell = first_frame(&mut app);
        assert_eq!((cell.symbol(), cell.fg), ("f", Color::Yellow), "back to F3");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn syntax_colours_on_the_classic_blue() {
        let (mut app, dir) = previewing_file("syntax_classic", "main.rs", RUST_TEXT);
        app.classic_style = true;
        let buf = settled_colours(&mut app);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        assert_eq!(buf[(x, y)].fg, classic::SYNTAX_KEYWORD_FG);
        assert_eq!(buf[(x, y)].bg, classic::BG);
        assert_eq!(buf[(x + 12, y + 1)].fg, classic::SYNTAX_STRING_FG);
        assert_eq!(buf[(x + 19, y + 1)].fg, classic::SYNTAX_COMMENT_FG);
        assert_eq!(buf[(x + 8, y + 1)].fg, classic::FILE_FG, "plain");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn find_matches_stay_visible_over_syntax_colours() {
        let (mut app, dir) = previewing_file("syntax_find", "main.rs", RUST_TEXT);
        settled_colours(&mut app);
        app.preview_focus = true;
        assert!(app.open_preview_find());
        for c in "kot".chars() {
            app.preview_find_key(
                crossterm::event::KeyCode::Char(c),
                crossterm::event::KeyModifiers::NONE,
            );
        }
        let buf = settled_colours(&mut app);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y + 1);
        assert_eq!(buf[(x + 13, y)].bg, SELECTION_BG, "the current match");
        assert_eq!(
            buf[(x + 22, y)].bg,
            FIND_MATCH_BG,
            "the other, in the comment"
        );
        assert_eq!(buf[(x + 12, y)].fg, Color::Green, "the string's quote");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn wrapped_lines_keep_their_syntax_colours() {
        let text = format!("let s = \"{}\";\n", "x".repeat(50));
        let (mut app, dir) = previewing_file("syntax_wrap", "main.rs", &text);
        app.wrap_lines = true;
        let buf = settled_colours(&mut app);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        assert_eq!(buf[(x, y)].fg, Color::Yellow);
        // Broken after "let s = ": the string runs over the next rows.
        for row in 1..3 {
            assert_eq!(buf[(x + 1, y + row)].symbol(), "x");
            assert_eq!(buf[(x + 1, y + row)].fg, Color::Green, "row {row}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The editor on `file`, holding `text`, in the right pane.
    fn editing_file(name: &str, file: &str, text: &str) -> (App, PathBuf) {
        let dir = crate::fs_ops::test_dir(&format!("pc_test_ui_{name}"));
        std::fs::write(dir.join(file), text).unwrap();
        let mut app = App::new().unwrap();
        app.classic_style = false;
        app.syntax_highlight = true;
        app.wrap_lines = false;
        app.left = crate::pane::Pane::new(dir.clone(), false).unwrap();
        app.active = Side::Left;
        app.editor = Some(Editor::open(&dir.join(file)).unwrap());
        (app, dir)
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn the_editor_colours_code_and_recolours_it_as_it_is_edited() {
        let (mut app, dir) = editing_file("syntax_editor", "main.rs", RUST_TEXT);
        let buf = settled_colours(&mut app);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        assert_eq!(buf[(x, y)].symbol(), "f");
        assert_eq!(buf[(x, y)].fg, Color::Yellow, "fn");
        assert!(buf[(x + 3, y)].modifier.contains(Modifier::BOLD), "main");
        assert_eq!(buf[(x + 4, y + 1)].fg, Color::Yellow, "let");
        assert_eq!(buf[(x + 8, y + 1)].fg, Color::Reset, "s");
        assert_eq!(buf[(x + 12, y + 1)].fg, Color::Green, "the string");
        assert_eq!(buf[(x + 19, y + 1)].fg, Color::Gray, "the comment");

        // "/*" typed at the start: all of it a comment now.
        let editor = app.editor.as_mut().unwrap();
        editor.apply(crate::editor::Command::Insert('/'));
        editor.apply(crate::editor::Command::Insert('*'));
        let buf = settled_colours(&mut app);
        assert_eq!(buf[(x + 4, y + 1)].symbol(), "l");
        assert_eq!(buf[(x + 4, y + 1)].fg, Color::Gray, "let, commented");
        assert_eq!(buf[(x, y + 2)].fg, Color::Gray, "the brace");

        // The cursor's selection wins over the colours.
        let editor = app.editor.as_mut().unwrap();
        editor.apply(crate::editor::Command::SelectAll);
        let buf = settled_colours(&mut app);
        assert_eq!(buf[(x + 4, y + 1)].bg, SELECTION_BG);
        assert_eq!(buf[(x + 4, y + 1)].fg, Color::Rgb(0, 0, 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn the_full_screen_editor_colours_code_on_the_classic_blue() {
        let (mut app, dir) = editing_file("syntax_editor_classic", "main.rs", RUST_TEXT);
        app.classic_style = true;
        app.editor_focus_mode = true;
        app.editor.as_mut().unwrap().full_screen = true;
        let buf = settled_colours(&mut app);
        // The frame's top border on row 0, the text from row 1.
        assert_eq!(buf[(1, 1)].symbol(), "f");
        assert_eq!(buf[(1, 1)].fg, classic::SYNTAX_KEYWORD_FG);
        assert_eq!(buf[(1, 1)].bg, classic::BG);
        assert_eq!(buf[(13, 2)].fg, classic::SYNTAX_STRING_FG);
        assert_eq!(buf[(9, 2)].fg, classic::FILE_FG, "plain");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn the_editor_scrolled_sideways_keeps_the_colours_on_their_letters() {
        let text = format!("{}let s = \"kot\";\n", " ".repeat(100));
        let (mut app, dir) = editing_file("syntax_editor_scroll", "main.rs", &text);
        let editor = app.editor.as_mut().unwrap();
        editor.apply(crate::editor::Command::Move {
            motion: crate::editor::Motion::End,
            select: false,
        });
        let buf = settled_colours(&mut app);
        let row: String = (RIGHT_INSIDE.x..RIGHT_INSIDE.x + RIGHT_INSIDE.width)
            .map(|x| buf[(x, RIGHT_INSIDE.y)].symbol().to_string())
            .collect();
        let at = row.find("let").expect(&row) as u16;
        let x = RIGHT_INSIDE.x + at;
        assert_eq!(buf[(x, RIGHT_INSIDE.y)].fg, Color::Yellow, "{row}");
        assert_eq!(buf[(x + 8, RIGHT_INSIDE.y)].fg, Color::Green, "{row}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn the_editor_goes_by_the_new_name_after_save_as() {
        let (mut app, dir) = editing_file("syntax_editor_rename", "main.rs", RUST_TEXT);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        assert_eq!(settled_colours(&mut app)[(x, y)].fg, Color::Yellow);
        app.editor.as_mut().unwrap().path = dir.join("main.txt");
        assert_eq!(settled_colours(&mut app)[(x, y)].fg, Color::Reset);
        // Untitled has no name to go by.
        app.editor = Some(Editor::untitled());
        app.editor.as_mut().unwrap().insert_text(RUST_TEXT);
        assert_eq!(settled_colours(&mut app)[(x, y)].fg, Color::Reset);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_syntax_setting_off_leaves_the_editor_plain() {
        let (mut app, dir) = editing_file("syntax_editor_off", "main.rs", RUST_TEXT);
        settled_colours(&mut app);
        app.syntax_highlight = false;
        let buf = settled_colours(&mut app);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        for (dx, dy) in [(0, 0), (12, 1), (19, 1)] {
            assert_eq!(buf[(x + dx, y + dy)].fg, Color::Reset, "{dx},{dy}");
        }
        assert!(!app.editor.as_ref().unwrap().syntax_pending());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_syntax_setting_off_shows_plain_text() {
        let (mut app, dir) = previewing_file("syntax_off", "main.rs", RUST_TEXT);
        settled_colours(&mut app);
        app.syntax_highlight = false;
        let buf = settled_colours(&mut app);
        let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
        for (dx, dy) in [(0, 0), (12, 1), (19, 1)] {
            assert_eq!(buf[(x + dx, y + dy)].fg, Color::Reset, "{dx},{dy}");
        }
        assert!(!buf[(x + 3, y)].modifier.contains(Modifier::BOLD));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_syntax_setting_is_offered_only_with_the_feature() {
        assert_eq!(
            SettingItem::ALL.contains(&SettingItem::SyntaxHighlight),
            crate::syntax::AVAILABLE
        );
    }
}
