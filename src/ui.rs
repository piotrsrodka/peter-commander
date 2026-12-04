use std::borrow::Cow;
use std::collections::HashMap;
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
    WHEEL_LINES,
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
use crate::pane::{self, Pane, PaneView, SortKey};
use crate::preview::{self, PreviewContent};
use crate::transfer::{TextField, Transfer};
use ratatui_image::Image;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn draw(frame: &mut Frame, app: &mut App) {
    // Recorded again by whichever is drawn.
    app.preview_title = Rect::default();
    app.editor_title = Rect::default();
    app.menu_bar_free = Rect::default();
    if app.editor.as_ref().is_some_and(|editor| editor.full_screen) {
        draw_full_screen_editor(frame, app);
    } else {
        draw_panels(frame, app);
    }
    // On the menu bar if it's to go there and fits, from a cell past the
    // last title; in the focus mode editor, with no bar, at the right end
    // of its top border, over the title; else on the bottom row as any
    // other.
    let focus_editor = app.menu_bar_free.width == 0
        && !app.menu_open
        && app.editor_focus_mode
        && app.editor.as_ref().is_some_and(|editor| editor.full_screen);
    let top = if focus_editor {
        // Inside the border's corners.
        let area = frame.area();
        Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            height: area.height.min(1),
            ..area
        }
    } else {
        Rect {
            x: app.menu_bar_free.x + 1,
            width: app.menu_bar_free.width.saturating_sub(1),
            ..app.menu_bar_free
        }
    };
    let at_top = app.flash_at_top && usize::from(top.width) >= MENU_BAR_FLASH_MIN;
    if let Some((message, _)) = &app.flash
        && at_top
    {
        draw_menu_bar_flash(frame, top, message, app.classic_style, focus_editor);
    } else if let Some((message, _)) = &app.flash {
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

/// The fewest cells a flash on the menu bar (or the focus mode editor's
/// top border) takes: "Copied: …" and a path's last few characters. With
/// less room it goes to the bottom row.
const MENU_BAR_FLASH_MIN: usize = 20;

/// A flash from a click at the top (`App::flash_on_menu_bar`) on the menu
/// bar, right of its titles, highlighted as a selected title is, and only
/// as wide as its text — at the left of `area`, or with `at_right` its
/// right (the focus mode editor's top border).
fn draw_menu_bar_flash(
    frame: &mut Frame,
    area: Rect,
    message: &str,
    classic_style: bool,
    at_right: bool,
) {
    let style = if classic_style {
        Style::default()
            .fg(classic::MENU_BAR_SELECTED_FG)
            .bg(classic::MENU_BAR_SELECTED_BG)
    } else {
        Style::default().fg(Color::White).bg(Color::Blue)
    };
    let text = format!(
        " {} ",
        fit_flash(message, usize::from(area.width).saturating_sub(2))
    );
    let width = (Span::raw(&text).width() as u16).min(area.width);
    let x = if at_right {
        area.right() - width
    } else {
        area.x
    };
    frame.render_widget(Paragraph::new(text).style(style), Rect { x, width, ..area });
}

/// `message` in `width` cells: too long, what follows its `: ` gives way
/// from the left, as a long path in a title does (`Copied: …/src/main.rs`).
fn fit_flash(message: &str, width: usize) -> String {
    match message.split_once(": ") {
        Some((head, tail)) if Span::raw(message).width() > width => {
            let room = width.saturating_sub(Span::raw(head).width() + 2);
            format!("{head}: {}", fit_path_title(tail, room))
        }
        _ => message.to_string(),
    }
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
    let text = fit_flash(message, row.width.saturating_sub(2) as usize);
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
/// it the line shows only while there's something typed on it, over the
/// panes' bottom row.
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
    // Nor text to select, but in a quick view of text.
    app.preview_text_area = Rect::default();

    if app.editor.is_some() {
        // The editor takes the other pane, like the quick view; the listing
        // beside it has the highlight only while it has the keyboard (a click).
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
                    (&mut app.preview_title, &mut app.preview_text_area),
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
                    (&mut app.preview_title, &mut app.preview_text_area),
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

    // Over the listing's bottom edge, the command line below left as it is.
    app.quick_search_box = match &app.quick_search {
        Some(query) => {
            let pane = match app.active {
                Side::Left => panes[0],
                Side::Right => panes[1],
            };
            draw_quick_search_box(frame, pane, query, app.classic_style, look.show_totals)
        }
        None => Rect::default(),
    };

    app.command_line_hit = if layout.command_line_shown {
        draw_command_line(frame, layout.command_line, app)
    } else if !app.command_line.is_empty() {
        // Typing still goes to the command line; while it has something
        // on it, it shows over the panes' bottom row, like the menu bar
        // over their top one.
        frame.render_widget(Clear, layout.command_line);
        draw_command_line(frame, layout.command_line, app)
    } else {
        None
    };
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
            InputDialog {
                title: kind.title(),
                prompt: kind.prompt(),
                ok: "OK",
            },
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
                InputDialog {
                    title: "Rename",
                    prompt: &format!("Rename \"{old_name}\" to:"),
                    ok: "OK",
                },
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
        Dialog::Settings {
            selected, button, ..
        } => draw_settings_dialog(frame, app, *selected, *button),
        Dialog::ConfirmChange(confirm) => {
            draw_change_confirm_dialog(frame, app.classic_style, confirm, app.dialog_cancel_focused)
        }
        Dialog::ConfirmGit(request) => {
            draw_git_confirm_dialog(frame, app.classic_style, request, app.dialog_cancel_focused)
        }
        Dialog::GitCommit(commit) => draw_input_dialog(
            frame,
            app.classic_style,
            InputDialog {
                title: crate::git_remote::Op::Commit.title(),
                prompt: &commit.prep.question(),
                ok: "Commit",
            },
            &commit.field,
            commit.editing,
            app.dialog_cancel_focused,
        ),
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
            "Ctrl+U    Swap Panels    Left and right change places, all along",
            "Ctrl+L    Show Logs      Recent status and error messages",
            "Ctrl+Q    Quit           Same as F10",
            "Alt+F1    Left = Right   Point left pane at right pane's dir",
            "Alt+F2    Right = Left   Point right pane at left pane's dir",
            "Alt+F/O/C Menu           Open the File/Options/Command menu",
            "Alt+L/R   Left/Right     That pane's view, sort, Re-read",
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
            "A click on the list beside it gives it the keys; Tab back.",
            "Esc clears a selection, or else closes the editor (also there).",
            "Closing and quitting ask first about unsaved changes.",
            "Ctrl+S        Save           Ctrl+Z/Y      Undo/redo",
            "F2            Rename the file  File menu    Save As...",
            "Ctrl+A        Select all     Ctrl+C/X/V    Copy/cut/paste",
            "Shift+arrows  Select         Ctrl+\u{2190}/\u{2192}      Move by word",
            "Home/End      Line start/end Ctrl+Home/End File start/end",
            "Tab           Indent         Shift+Tab     Unindent",
            "Tab: spaces, or a tab in Makefiles, Go, tab-indented files;",
            "with lines selected, Tab/Shift+Tab shift them all.",
            "Ctrl+Bksp/Del Delete a word  F9, Alt+E     Menu, Edit menu",
            "Ctrl+F        Find           F3/Shift+F3   Next/previous",
            "Ctrl+G        Go to line     12, or 12:5 for line and column",
            "Ctrl+U        Swap panels    The editor along; not full screen",
            "In Find, typing searches as you go (case doesn't matter);",
            "Enter keeps the match selected, Esc clears it; F3 goes on.",
            "Options > Wrap Lines wraps long lines, F3's as well.",
            "Code is coloured as in F3 (Settings: Syntax highlighting).",
            "Settings: Line numbers shows them down the left, F3's too,",
            "and lights up the cursor's line.",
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
            "Typed on: Left/Right (Ctrl: by word), Home/End, Del edit it.",
            "Esc clears it, or closes F3's view. A paste never runs it:",
            "only its first line goes in, to check and run with Enter.",
            "Its prompt is that directory's name; Settings: Full path prompt.",
            "",
            "Left/Right menus, for that pane: Full or Brief (no columns),",
            "Two Columns (Brief's names in two; \u{2190}/\u{2192} go across),",
            "Tree, the Size/Date/Time columns, the sort (Name, Extension,",
            "Time, Size; the same again reverses it) and Re-read. Space",
            "there applies an item and keeps the menu open (Enter then",
            "only closes it). Each pane keeps its own for the next start.",
            "A column header sorts too; sorted by type, Name's says Type",
            "and reverses it.",
            "",
            "File > Rename Selected (one or more marked): the names, one per",
            "line, in the built-in editor (Settings: External editor: in",
            "$EDITOR); saved and closed, it asks before renaming.",
            "",
            "Copy/Move show a progress window: Esc or [ Background ] lets it",
            "run while you work; Ctrl+B shows it again.",
            "",
            "Tab onto the F3 preview: see the Quick view page.",
            "Mouse: see the Mouse page.",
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
            "A drag selects text, a double click a word, Shift+click",
            "stretches it; Ctrl+A all, Ctrl+C copies it, Esc lets go.",
            "Code is coloured by its syntax, known from the file's name or",
            "first line (Settings: Syntax highlighting), in a diff too;",
            "lines over 16 KB stay plain.",
            "The bottom line counts a text's lines and words (n+: of",
            "the first 1 MB only), a diff's added and removed lines.",
            "",
            "A binary file shows as hex: offset, bytes and their characters",
            "(as in DOS, code page 437), 16 bytes a row or 8 when narrow.",
            "With the keys on the preview:",
            "F3        Hex/Text      Switch a text file to hex and back",
            "F5        Goto          Go to 0x1A40, 1A40h, 6720 or 50%",
            "A changed file opens as its diff: F3 goes Diff, Text, Hex",
            "and back (the key names the next). A changed binary file",
            "shows as binaries do, \"modified (binary)\" on the bottom line.",
            "Options > Hex View turns hex on and off. Another file starts",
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
            "                        and History: the rest, 100 at a time",
            "Enter     Go to file    The listing, in its directory, on it",
            "          (commit)      Its files; F3 shows a diff, .. goes back",
            "F2        Stage         Stage the file (staged: Unstage); the cursor",
            "                        stays in its group; conflict markers: asks",
            "F3        Diff          Its diff: staged, unstaged or a new file",
            "F4        Edit          Edit the file, while it's there",
            "F8        Discard       Asks first: undo its changes (staged:",
            "                        back to HEAD); new files go to the trash",
            "Esc       Back          The listing as it was (Ctrl+G as well)",
            "After Enter, the next Ctrl+G brings the view back as it was.",
            "",
            "F3 on a changed file in the listing shows its diff with HEAD.",
            "Ctrl+D in a diff: readable (no +/-, coloured text, a line",
            "\u{2500}\u{2500} line 12 for each hunk) or git's own; Settings picks",
            "the one to start with. Ctrl+G there: a line of the new file.",
            "The view follows git by itself, with Git status off as well.",
            "",
            "Command > Git Fetch (never by itself), Pull (asked; fast-forward",
            "only), Commit (what F2 staged), Push (asked). Git asks no passwords.",
        ],
    ),
    (
        "Tree",
        &[
            "Left/Right > Tree lists a pane as a tree, with Full or Brief:",
            "the columns stay as they're set; Two Columns waits for flat.",
            "",
            "\u{2192}         Open        A closed directory opens below it;",
            "                      on an open one: to its first entry",
            "\u{2190}         Close       An open directory closes; anywhere",
            "                      else: up to the directory it's in",
            "Enter     Go in       The directory becomes the pane's, as",
            "                      always; .. goes up and keeps it open",
            "Mouse     \u{25b8}/\u{25be}         A click on the triangle opens/closes",
            "",
            "With text on the command line, \u{2190}/\u{2192} are its own.",
            "F3, F4, F5, F6, F8, Rename and marks work on nested files where",
            "they are; marks can come from several levels (Rename Selected",
            "wants them in one directory). MkDir and New File make theirs",
            "in the directory of the row under the cursor. Quick search",
            "goes by the names shown. Open directories stay open after a",
            "reload; an archive is always listed flat (Tree is gray there).",
        ],
    ),
    (
        "Mouse",
        &[
            "With Settings: App mouse clicks (Terminal mouse: the terminal's",
            "own, to select text):",
            "",
            "Click     A row: the cursor goes there, the pane gets the keys",
            "Double    Opens the row, as Enter; a text file (a script too)",
            "          in the editor, as F4",
            "Right     Marks the row, as Insert; the cursor stays put",
            "Wheel     Scrolls the list or view under it; the cursor and",
            "          the keyboard stay where they are",
            "Header    Sorts by that column, again the other way",
            "Title     A click on the path in a title copies it",
            "Split     Drag the border between the two sides (20 columns",
            "          each at least), kept for the next start;",
            "          a double click on it (or Options > Equal Panes)",
            "          puts it back at 50/50",
            "",
            "The menu bar, its items and the F-key bar take clicks, and",
            "so do dialogs' buttons and fields, Settings' switches and",
            "this box's footer. In the editor a click places the cursor,",
            "Shift+click or a drag selects, in F3's text too (a double",
            "click: a word). A click on the command line moves its",
            "cursor; one on the quick view gives it the keys.",
            "Tree: a click on \u{25b8}/\u{25be} opens or closes the directory.",
            "The pointer turns to a hand over what takes a click, where",
            "the terminal can (OSC 22).",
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
    /// A divider inside a section, as the ones between sections but with a
    /// title centred in it (`──── Appearance ────`).
    Rule(&'a str),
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
            // The title with a stretch of line on each side.
            DialogLine::Rule(title) => Span::raw(*title).width() + 8,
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
/// The dialogs' frame, NC's double line in their colours — for
/// `draw_dialog_box` and the small boxes placed elsewhere (quick search).
fn dialog_frame(pal: &DialogPalette) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(pal.border_fg))
        .style(Style::default().bg(pal.bg).fg(pal.fg))
}

/// The narrowest the quick search box's inside is, as long as the pane
/// has room for it.
const QUICK_SEARCH_MIN_INNER: u16 = 22;

/// Quick search's box, as in Norton Commander: "Search:" and what's typed
/// so far, in a small dialog frame sitting on the bottom edge of `pane`
/// (its bottom border on the pane's), near its left end — over the
/// pane's status row, with `over_status`; without one, the frame would
/// hide the listing's last rows (the match, maybe), so the line alone goes
/// on the bottom border instead. Too long a query shows its end, by the
/// cursor; a narrow pane cuts the box to fit. Returns where it went.
fn draw_quick_search_box(
    frame: &mut Frame,
    pane: Rect,
    query: &str,
    classic_style: bool,
    over_status: bool,
) -> Rect {
    let pal = dialog_palette(classic_style);
    let label = " Search: ";
    let label_width = Span::raw(label).width() as u16;
    let query_width = Span::raw(query).width() as u16;
    // A cell for the cursor, and one of padding at the right.
    let natural = (label_width + query_width + 2).max(QUICK_SEARCH_MIN_INNER);
    let x = if pane.width >= QUICK_SEARCH_MIN_INNER + 6 {
        pane.x + 2
    } else {
        pane.x
    };
    let width = (natural + 2).min(pane.right().saturating_sub(x));
    let height = if over_status { 3 } else { 1 };
    if width < 3 || pane.height < height {
        return Rect::default();
    }
    let area = Rect {
        x,
        y: pane.bottom() - height,
        width,
        height,
    };
    frame.render_widget(Clear, area);
    let inner = if over_status {
        let block = dialog_frame(&pal);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        // Between the border's own ends, in the dialogs' colours.
        let inner = Rect {
            x: area.x + 1,
            width: area.width - 2,
            ..area
        };
        let border = Style::default().fg(pal.border_fg).bg(pal.bg);
        let buf = frame.buffer_mut();
        buf[(area.x, area.y)]
            .set_symbol("\u{2561}")
            .set_style(border);
        buf[(area.right() - 1, area.y)]
            .set_symbol("\u{255e}")
            .set_style(border);
        frame.render_widget(
            Paragraph::new("").style(Style::default().bg(pal.bg).fg(pal.fg)),
            inner,
        );
        inner
    };
    let field_width = inner.width.saturating_sub(label_width + 1) as usize;
    // The query's end, by the cursor at the end of it: `…` for the rest.
    let room = field_width.saturating_sub(1);
    let shown = if Span::raw(query).width() <= room {
        query.to_string()
    } else {
        let mut tail = String::new();
        let mut used = 1;
        for c in query.chars().rev() {
            let w = Span::raw(c.to_string()).width();
            if used + w > room {
                break;
            }
            used += w;
            tail.insert(0, c);
        }
        format!("\u{2026}{tail}")
    };
    let field = Style::default().bg(pal.field_bg).fg(pal.field_fg);
    let mut spans = vec![Span::raw(label)];
    if field_width > 0 {
        let used = Span::raw(shown.as_str()).width() + 1;
        spans.push(Span::styled(shown, field));
        spans.push(Span::styled(" ", field.add_modifier(Modifier::REVERSED)));
        spans.push(Span::styled(
            " ".repeat(field_width.saturating_sub(used)),
            field,
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), inner);
    area
}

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
    // A section after the first that opens with a titled divider takes
    // that as its divider, instead of a plain one above it.
    let ruled = |idx: usize, section: &[DialogLine]| {
        idx > 0 && matches!(section.first(), Some(DialogLine::Rule(_)))
    };
    let ruled_count = sections
        .iter()
        .enumerate()
        .filter(|(idx, section)| ruled(*idx, section))
        .count();
    let screen_height = frame.area().height;
    let kept = fit_sections(
        &sections.iter().map(Vec::len).collect::<Vec<_>>(),
        screen_height.saturating_sub(2) as usize + ruled_count,
    );
    let sections: Vec<Vec<DialogLine>> = sections
        .into_iter()
        .zip(kept)
        .map(|(mut section, keep)| {
            let cut = keep < section.len();
            section.truncate(keep);
            // A titled divider cut off from what it heads goes too.
            if cut && matches!(section.last(), Some(DialogLine::Rule(_))) {
                section.pop();
            }
            section
        })
        .filter(|section| !section.is_empty())
        .collect();
    let divider_count = (1..sections.len())
        .filter(|&idx| !ruled(idx, &sections[idx]))
        .count();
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

    let block = dialog_frame(pal).title_top(Line::from(format!(" {title} ")).centered());

    let mut lines: Vec<Line> = Vec::new();
    let mut divider_rows: Vec<u16> = Vec::new();
    // Clickable parts as (content row, first cell, width, hit), relative to
    // the box's inside; placed on the screen once the box is.
    let mut hit_cells: Vec<(u16, usize, usize, DialogHit)> = Vec::new();
    for (idx, section) in sections.into_iter().enumerate() {
        if idx > 0 && !ruled(idx, &section) {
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
                DialogLine::Rule(title) => {
                    divider_rows.push(lines.len() as u16);
                    let title = format!(" {title} ");
                    let before = inner_width.saturating_sub(Span::raw(&title).width()) / 2;
                    let after = inner_width.saturating_sub(before + Span::raw(&title).width());
                    Line::from(Span::styled(
                        format!("{}{title}{}", "─".repeat(before), "─".repeat(after)),
                        Style::default().fg(pal.border_fg),
                    ))
                }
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

/// Command > Git Push or Git Pull: what's about to run, Push (or Pull)
/// focused, Cancel beside it.
fn draw_git_confirm_dialog(
    frame: &mut Frame,
    classic_style: bool,
    request: &crate::git_remote::Request,
    cancel: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let lines = request
        .question
        .iter()
        .map(|line| {
            DialogLine::Text(Line::from(Span::styled(
                line.clone(),
                Style::default().fg(pal.fg),
            )))
        })
        .collect();
    let sections = vec![
        lines,
        vec![button_row(
            &[(request.button, !cancel), ("Cancel", cancel)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, request.op.title(), sections, false)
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
/// What an input dialog says: its title, the line over the field and the
/// confirming button.
struct InputDialog<'a> {
    title: &'a str,
    prompt: &'a str,
    ok: &'a str,
}

fn draw_input_dialog(
    frame: &mut Frame,
    classic_style: bool,
    text: InputDialog,
    field: &TextField,
    editing: bool,
    cancel_focused: bool,
) -> DialogTiles {
    let pal = dialog_palette(classic_style);
    let (ok_focused, cancel_focused) = focused_buttons(editing, cancel_focused);
    let sections = vec![
        vec![DialogLine::Text(Line::from(Span::styled(
            text.prompt.to_string(),
            Style::default().fg(pal.fg),
        )))],
        vec![text_field_line(field, editing, frame.area().width, &pal)],
        vec![button_row(
            &[(text.ok, ok_focused), ("Cancel", cancel_focused)],
            &pal,
        )],
    ];
    draw_dialog_frame(frame, classic_style, text.title, sections, true)
}

/// After the git status switch's right label when git can't be run.
const SETTING_GIT_NOT_FOUND: &str = "(git not found)";

const SETTINGS_HINT: &str =
    "\u{2191}/\u{2193}/Tab move   \u{2190}/\u{2192}/Space toggle   Enter save   Esc cancel";

/// Each setting is shown as a two-way switch — "left label [ ]----[x] right
/// label" — rather than a single generic checkbox, so both what's on and
/// what's off are named in positive language instead of one hard-to-phrase
/// boolean. The left column is padded to the widest left label so the
/// switches themselves line up in a column; the selected row is a full-width
/// highlighted bar, like the fields in the other dialogs.
const SWITCH_TRACK: &str = "----";

/// `button` is the focused button (0 Save, 1 Cancel); while it's set no
/// switch is highlighted, and while it isn't no button is.
fn draw_settings_dialog(
    frame: &mut Frame,
    app: &App,
    selected: usize,
    button: Option<usize>,
) -> DialogTiles {
    let pal = dialog_palette(app.classic_style);
    let left_col_width = SettingItem::ALL
        .iter()
        .map(|item| item.sides()[0].0.chars().count())
        .max()
        .unwrap_or(0);
    // With the preset selected, its group is highlighted with it: what
    // Left/Right there switches.
    let selected = if button.is_some() {
        None
    } else {
        Some(selected)
    };
    let preset_selected =
        selected.and_then(|idx| SettingItem::ALL.get(idx)) == Some(&SettingItem::InfoPreset);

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
        let left = format!(" {left_label:<left_col_width$} {left_box}{track_left}");
        let right = format!("{track_right}{right_box} {right_label:<right_col_width$} ");
        let highlighted = Some(idx) == selected || (preset_selected && item.in_info_preset_group());
        let (mut style, fill_bg) = if highlighted {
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
    // The preset with its group, then the other settings in groups under
    // titled dividers. A blank line around each group where the screen has
    // room; 80x24 takes the box without them, the hint then written into
    // the divider over the buttons to save two rows.
    let mut groups: Vec<Vec<(usize, &SettingItem)>> = Vec::new();
    for (idx, item) in SettingItem::ALL.iter().enumerate() {
        match groups.last_mut() {
            Some(group) if item.group_title().is_none() => group.push((idx, item)),
            _ => groups.push(vec![(idx, item)]),
        }
    }
    let titles = groups.len() - 1;
    // Rows, titled dividers, the hint's divider, buttons and the border.
    let compact_height = SettingItem::ALL.len() + titles + 1 + 1 + 2;
    // Two blank lines a group, and the hint on a line of its own between
    // two dividers.
    let roomy_height = compact_height + 2 * groups.len() + 2;
    let roomy = usize::from(frame.area().height) >= roomy_height;
    let mut settings = Vec::new();
    for group in groups {
        if let Some(title) = group[0].1.group_title() {
            settings.push(DialogLine::Rule(title));
        }
        if roomy {
            settings.push(DialogLine::Text(Line::from("")));
        }
        settings.extend(group.into_iter().map(row));
        if roomy {
            settings.push(DialogLine::Text(Line::from("")));
        }
    }
    let buttons = button_row(
        &[("Save", button == Some(0)), ("Cancel", button == Some(1))],
        &pal,
    );
    let sections = if roomy {
        let hint = DialogLine::Centered(Line::from(Span::styled(
            SETTINGS_HINT,
            Style::default().fg(pal.fg),
        )));
        vec![settings, vec![hint], vec![buttons]]
    } else {
        vec![settings, vec![DialogLine::Rule(SETTINGS_HINT), buttons]]
    };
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
        // The first letter is the Alt+letter that opens it, picked out as
        // in Norton Commander.
        let mut letters = category.title.chars();
        let first = letters.next().map(String::from).unwrap_or_default();
        spans.push(Span::styled(" ", style));
        spans.push(Span::styled(
            first,
            menu_hotkey_style(style, app.classic_style, is_selected),
        ));
        spans.push(Span::styled(format!("{} ", letters.as_str()), style));
    }
    let bar_bg = if app.classic_style {
        classic::MENU_BAR_BG
    } else {
        Color::Gray
    };
    let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(bar_bg));
    frame.render_widget(bar, area);
    app.menu_bar_free = Rect {
        x,
        width: area.right().saturating_sub(x),
        ..area
    };

    // A job sent to the background keeps a small readout at the right end
    // of the menu bar (Command > Show Progress, or Ctrl+B, brings the window
    // back); a Git Push or Pull running has one too, left of it.
    let mut readouts = Vec::new();
    if let Some(job) = &app.job
        && !app.job_visible
    {
        let percent = (job_fraction(&job.progress()) * 100.0) as u32;
        readouts.push(format!(" {} {percent}%  Ctrl+B ", job.kind.verb()));
    }
    if let Some(git_op) = &app.git_op
        && git_op.is_running()
    {
        readouts.push(format!(" {} ", git_op.op.busy()));
    }
    let style = if app.classic_style {
        Style::default()
            .fg(classic::MENU_BAR_SELECTED_FG)
            .bg(classic::MENU_BAR_SELECTED_BG)
    } else {
        Style::default().fg(Color::White).bg(Color::Blue)
    };
    let mut right = area.right();
    for label in readouts {
        let width = (label.chars().count() as u16).min(right.saturating_sub(area.x));
        app.menu_bar_free.width = app.menu_bar_free.width.saturating_sub(width);
        right -= width;
        frame.render_widget(
            Paragraph::new(label).style(style),
            Rect {
                x: right,
                width,
                ..area
            },
        );
    }
}

/// The menu bar title's first letter (its Alt+letter): Norton Commander's
/// yellow on the classic turquoise bar, red on the terminal theme's gray
/// one; on the open title, whose colours say it's open, underlined instead.
fn menu_hotkey_style(title: Style, classic_style: bool, selected: bool) -> Style {
    match (selected, classic_style) {
        (true, _) => title.add_modifier(Modifier::UNDERLINED),
        (false, true) => title.fg(classic::MENU_BAR_HOTKEY_FG),
        (false, false) => title.fg(Color::Yellow).add_modifier(Modifier::BOLD),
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
/// agree. The name always shows; Size, Date and Time show where the pane's
/// view has them (`PaneView`: none in Brief), dropped whole, Time first,
/// when the pane is too narrow for them.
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
    /// of `inner_width` the shown columns leave. Only the columns `view`
    /// has can show.
    fn for_width(inner_width: u16, shared_width: u16, view: PaneView) -> Self {
        let inner = inner_width as usize;
        let fits = inner_width.min(shared_width) as usize;
        let full = !view.brief;
        let layout = |pad, size: bool, date: bool, time: bool| Columns {
            pad,
            name: 0,
            size: size && full && view.size,
            date: date && full && view.date,
            time: time && full && view.time,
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

/// The command line's prompt: the directory commands run in. With
/// `full_path` its whole path, as just its own name on a screen 48 columns
/// wide or less, so there's room to type; without, always just its name —
/// `~` for `home`, `/` for the root.
fn command_prompt(cwd: &Path, width: u16, full_path: bool, home: Option<&Path>) -> String {
    if !full_path && home == Some(cwd) {
        return "~> ".to_string();
    }
    let shown = match cwd.file_name() {
        Some(name) if !full_path || width <= 48 => name.to_string_lossy(),
        _ => cwd.to_string_lossy(),
    };
    format!("{shown}> ")
}

/// Returns where the typed text went (see `App::command_line_hit`).
fn draw_command_line(frame: &mut Frame, area: Rect, app: &App) -> Option<(Rect, usize)> {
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
    let mut hit = None;
    // The 1-column indent looks right against the terminal's own
    // background, but looks off-balance once the row has its own solid
    // blue/black backgrounds (classic mode) — skip it there.
    if !app.classic_style {
        spans.push(Span::styled(" ", indent_style));
    }
    let home = dirs::home_dir();
    let prompt = command_prompt(cwd, area.width, app.full_path_prompt, home.as_deref());
    let text_x = u16::from(!app.classic_style) + Span::raw(prompt.as_str()).width() as u16;
    spans.push(Span::styled(
        prompt,
        Style::default().fg(cwd_fg).add_modifier(Modifier::BOLD),
    ));
    // What's typed, scrolled sideways to keep the cursor in view: a
    // reversed cell, as in the dialogs' fields, while the keyboard is
    // here and something is typed (nothing typed, the line looks as it
    // always did).
    let style = Style::default().fg(typed_text_fg);
    let field = &app.command_line;
    let chars: Vec<char> = field.text().chars().collect();
    let cursor = field.cursor();
    let room = area.width.saturating_sub(text_x) as usize;
    let (start, end) = visible_chars(&chars, cursor, room.max(1));
    let slice = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    let mut first_x = text_x;
    if start > 0 {
        spans.push(Span::styled("…", style));
        first_x += 1;
    }
    if field.is_empty() || !app.command_line_has_keyboard() {
        spans.push(Span::styled(slice(start, end), style));
    } else {
        spans.push(Span::styled(slice(start, cursor), style));
        let under = chars.get(cursor).map_or(" ".to_string(), char::to_string);
        spans.push(Span::styled(under, style.add_modifier(Modifier::REVERSED)));
        if end > cursor + 1 {
            spans.push(Span::styled(slice(cursor + 1, end), style));
        }
    }
    if end < chars.len() {
        spans.push(Span::styled("…", style));
    }
    if !field.is_empty() && first_x < area.width {
        hit = Some((
            Rect::new(area.x + first_x, area.y, area.width - first_x, 1),
            start,
        ));
    }
    let line = Line::from(spans);
    let paragraph = if app.classic_style {
        Paragraph::new(line).style(Style::default().bg(classic::PROMPT_BG))
    } else {
        Paragraph::new(line)
    };
    frame.render_widget(paragraph, area);
    hit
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
    /// Line numbers beside the text: the F-key numbers' light grey, a
    /// step back from the turquoise text yet clearly readable on the blue;
    /// the thin line after them in the inactive border's darker cyan.
    pub const LINE_NUMBER_FG: Color = FN_KEY_NUM_FG;
    pub const LINE_NUMBER_LINE_FG: Color = INACTIVE_BORDER_FG;
    /// The editor's cursor line: its number in white, and a band of a
    /// slightly lighter blue behind its text.
    pub const CURRENT_LINE_NUMBER_FG: Color = DIR_FG;
    pub const CURRENT_LINE_BG: Color = Color::Rgb(0x10, 0x10, 0xD0);
    /// Behind the bracket at the editor's cursor and its partner: a teal
    /// blue, apart from the cursor-line band's, under the cyan text.
    pub const MATCHING_BRACKET_BG: Color = Color::Rgb(0x00, 0x55, 0xAA);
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
    // not black, with mostly-white text; a title's accelerator letter is
    // yellow, as in the reference screenshot.
    pub const MENU_BG: Color = Color::Rgb(0, 170, 170);
    pub const MENU_BAR_BG: Color = MENU_BG;
    pub const MENU_BAR_FG: Color = Color::Rgb(255, 255, 255);
    pub const MENU_BAR_HOTKEY_FG: Color = Color::Rgb(0xFF, 0xFF, 0x55);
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
    // Each directory's marks, looked up once a frame: the pane's own,
    // and in the tree each open one's.
    let mut dir_marks: HashMap<&str, Option<Cow<git::DirMarks>>> = HashMap::new();
    if git.is_some() {
        for entry in &pane.entries {
            let parent = entry.parent_rel();
            if !dir_marks.contains_key(parent) {
                dir_marks.insert(parent, pane.dir_marks(parent));
            }
        }
    }
    let marks_of = |entry: &pane::Entry| {
        dir_marks
            .get(entry.parent_rel())
            .and_then(|marks| marks.as_deref())
    };
    let tree = pane.tree_active();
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
    let columns = Columns::for_width(area.width.saturating_sub(2), columns_width, pane.view);
    // The status row's columns: the cursor entry's size and date even in
    // Brief, as Norton Commander's mini status has them.
    let status_columns = if pane.view.brief {
        Columns::for_width(
            area.width.saturating_sub(2),
            columns_width,
            PaneView::default(),
        )
    } else {
        columns
    };
    // A listing row's line, laid out by `columns` (in Two Columns, one
    // column's width of name).
    let row_line = |idx: usize, entry: &pane::Entry, columns: Columns| -> Line<'static> {
        // In a work tree the name column ends in a space and the git
        // marker, kept while the pane moves between directories so the
        // layout doesn't jump each time; outside one, it's all name.
        let name_text_width = if git.is_some() {
            columns.name.saturating_sub(GIT_MARKER_WIDTH)
        } else {
            columns.name
        };
        {
            let is_marked = pane.marked.contains(&entry.name);
            let marks = marks_of(entry);
            let ignored = marks.is_some_and(|m| m.is_ignored(entry.leaf()));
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
            let name = if tree {
                fit_name(&tree_label(pane, entry), name_text_width)
            } else {
                fit_name(&entry.name, name_text_width)
            };
            // Padded even when empty (".." has no date), so every row — and
            // the cursor bar on it — spans the full width.
            if git.is_none() {
                let label = columns.cells(&name, &size_label, &date);
                return Line::from(Span::styled(label, style));
            }
            let kind = marks.and_then(|m| m.kind_of(entry.leaf()));
            // The cursor bar and a marked entry look as they always do,
            // marker included; elsewhere it gets its own muted color.
            let marker_style = match kind {
                Some(kind) if !is_cursor && !is_marked => {
                    Style::default().fg(git_marker_fg(kind, classic_style))
                }
                _ => style,
            };
            let marker = kind.map_or(' ', git::Kind::marker);
            Line::from(vec![
                Span::styled(format!("{name} "), style),
                Span::styled(marker.to_string(), marker_style),
                Span::styled(columns.cells("", &size_label, &date), style),
            ])
        }
    };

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
                let name = fit_name(&entry.name, status_columns.name);
                status_columns.cells(&name, &size, &date)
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

    // Two Columns: the names down the first column, then on down the
    // second, split by a line; one column where there's no room for two.
    let two_columns = (pane.wants_two_columns()
        && list_area.height > 0
        && usize::from(list_area.width) > 2 * MIN_TWO_COLUMN_WIDTH)
        .then(|| {
            let first = (list_area.width - 1) / 2;
            let column = |x: u16, width: u16| Rect {
                x,
                width,
                ..list_area
            };
            [
                column(list_area.x, first),
                column(list_area.x + first + 1, list_area.width - first - 1),
            ]
        });
    // What `columns` is for each part of the header: the whole of it, or
    // each column with just its name.
    let header_parts: Vec<(Rect, Columns)> = match two_columns {
        Some(parts) => parts
            .iter()
            .map(|part| {
                let columns = Columns::for_width(part.width, u16::MAX, pane.view);
                (*part, columns)
            })
            .collect(),
        None => vec![(list_area, columns)],
    };
    if let Some(header) = header_area {
        for &(part, columns) in &header_parts {
            let rect = Rect {
                x: part.x,
                width: part.width,
                ..header
            };
            frame.render_widget(Paragraph::new(column_header_line(pane, columns)), rect);
        }
    }

    // Always keep the selection tracked (not just while active) so the
    // persisted `list_state`'s scroll offset stays correct for this pane
    // even while the other pane has focus; the `is_active` check above is
    // what actually hides the highlight when inactive.
    list_state.select(Some(pane.selected));
    let count = pane.entries.len();
    let height = usize::from(list_area.height);
    let (first, max_offset, targets, second_targets) = if let Some(parts) = two_columns {
        // Scrolled a column at a time: the first shown is always the top
        // of a column, the cursor brought into sight by the column it's
        // in coming in at either side; the last column never further left
        // than the second.
        let max_offset = count.div_ceil(height).saturating_sub(2) * height;
        let mut first = list_state.offset() / height * height;
        if let Some(top) = pane.wheel_top {
            first = top / height * height;
        } else if pane.selected < first {
            first = pane.selected / height * height;
        } else if pane.selected >= first + 2 * height {
            first = (pane.selected / height - 1) * height;
        }
        let first = first.min(max_offset);
        *list_state.offset_mut() = first;
        let mut column_targets = parts.iter().enumerate().map(|(n, part)| {
            let columns = Columns::for_width(part.width, u16::MAX, pane.view);
            let start = first + n * height;
            let shown = start.min(count)..(start + height).min(count);
            let lines: Vec<Line> = shown
                .clone()
                .map(|idx| row_line(idx, &pane.entries[idx], columns))
                .collect();
            frame.render_widget(Paragraph::new(lines), *part);
            (start..start + height)
                .map(|idx| (idx < count).then_some(idx))
                .collect::<Vec<_>>()
        });
        let targets = column_targets.next().unwrap_or_default();
        let second = column_targets.next().unwrap_or_default();
        (first, max_offset, targets, second)
    } else {
        // The cursor row's highlight is already baked into its line's
        // style (so a marked entry can keep its own fg there), so `List`
        // itself doesn't need a `highlight_style` patched on top.
        let list = List::new(
            pane.entries
                .iter()
                .enumerate()
                .map(|(idx, entry)| ListItem::new(row_line(idx, entry, columns))),
        );
        // `List` only scrolls to keep the selection in view, so a listing
        // that got shorter (a deleted file) or a taller window would leave
        // blank rows under the last entry while others sit scrolled off
        // the top.
        let max_offset = count.saturating_sub(height);
        *list_state.offset_mut() = list_state.offset().min(max_offset);
        if let Some(top) = pane.wheel_top {
            // Scrolled by the wheel: drawn from there, without the
            // selection that would scroll it back to the cursor (its
            // highlight is in the items anyway). Kept in `list_state`, so
            // the next key scrolls on from here.
            *list_state.offset_mut() = top.min(max_offset);
            let mut shown = ListState::default().with_offset(list_state.offset());
            frame.render_stateful_widget(list, list_area, &mut shown);
        } else {
            frame.render_stateful_widget(list, list_area, list_state);
        }
        // Read after drawing: `List` scrolls to keep the cursor in sight.
        let first = list_state.offset();
        let targets = (first..first + height)
            .map(|idx| (idx < count).then_some(idx))
            .collect();
        (first, max_offset, targets, Vec::new())
    };
    let headers = header_area.map_or_else(Vec::new, |header| {
        header_parts
            .iter()
            .flat_map(|&(part, columns)| {
                columns
                    .header_cells()
                    .into_iter()
                    .map(move |(idx, start, width)| (part.x, idx, start, width))
            })
            .map(|(x, idx, start, width)| {
                let rect = Rect {
                    x: x + start as u16,
                    width: width as u16,
                    ..header
                };
                // Sorted by type, Name's header shows it (see
                // `column_header_line`), and a click there turns it around.
                let key = match idx {
                    0 if pane.sort_key == SortKey::Extension => SortKey::Extension,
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
        // In a work tree the branch stands out, in NC's yellow.
        let has_branch = matches!(status_kind, StatusKind::Git)
            && git.is_some_and(|git| git.status.branch_label(false).is_some());
        let status_line = match status_text {
            Some(text) if has_branch => branch_status_line(text, branch_style(classic_style)),
            text => Line::raw(text.unwrap_or_default()),
        };
        let status_paragraph =
            Paragraph::new(status_line)
                .style(status_style)
                .alignment(match status_kind {
                    StatusKind::Marked | StatusKind::Git | StatusKind::Totals => Alignment::Center,
                    StatusKind::Entry => Alignment::Left,
                });
        draw_pane_footer(frame, area, list_area, status_paragraph, border_style);
    }

    // Two Columns' line between them shows with the headers off too.
    let column_split = two_columns.map(|[first, _]| first.right());
    if let Some(split) = column_split {
        let lines = vec![usize::from(split - list_area.x)];
        draw_column_separators(frame, area, list_area, header_area, lines, border_style);
    } else if show_headers {
        let lines = columns.lines();
        draw_column_separators(frame, area, list_area, header_area, lines, border_style);
    }
    PaneHits {
        rows: list_area,
        targets,
        column_split,
        second_targets,
        headers,
        title: title_rect(area, &title),
        offset: first,
        max_offset,
        wheel_step: if two_columns.is_some() {
            height
        } else {
            WHEEL_LINES
        },
    }
}

/// The narrowest a column of Two Columns gets: narrower, the pane lists
/// its names in one.
const MIN_TWO_COLUMN_WIDTH: usize = 8;

/// The tree's triangles before a directory, closed and open — the same the
/// Changes view puts before an unpushed commit.
const TRIANGLE_CLOSED: char = '\u{25b8}';
const TRIANGLE_OPEN: char = '\u{25be}';

/// A row's name in the tree: two cells in per level, then a directory's
/// triangle (two spaces for a file or `..`, so the names line up) and the
/// name alone.
fn tree_label(pane: &Pane, entry: &pane::Entry) -> String {
    let indent = "  ".repeat(entry.depth);
    let mark = if !entry.is_dir || entry.name == ".." {
        ' '
    } else if pane.is_expanded(entry) {
        TRIANGLE_OPEN
    } else {
        TRIANGLE_CLOSED
    };
    format!("{indent}{mark} {}", entry.leaf())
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
    let branch = status.and_then(|status| status.branch_label(true));
    let title = status
        .map(|status| {
            let name = status.root.file_name().map_or_else(
                || status.root.to_string_lossy(),
                |name| name.to_string_lossy(),
            );
            match &branch {
                Some(branch) => format!("{name} ({branch})"),
                None => name.into_owned(),
            }
        })
        .unwrap_or_default();
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style);
    // The marker plain, as the title's other text; the branch in the
    // same yellow as on the listing's status row.
    let with_label = inside >= label.len() + 1 + MIN_TITLE_PATH;
    let shown_title = if with_label {
        fit_path_title(&title, inside - label.len() - 1)
    } else {
        fit_path_title(&title, inside)
    };
    block = block.title(branch_title_line(
        &shown_title,
        branch.as_deref(),
        branch_style(classic_style),
    ));
    if with_label {
        block = block.title_top(Line::from(label).right_aligned());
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
                lines.push(row_line(TRIANGLE_CLOSED, file_fg, pieces, is_cursor));
                targets.push(Some(changes.rows.len() + n));
            }
        }
        // Said above History too, which isn't a change.
        if lines.is_empty() {
            let note = if changes.is_waiting() {
                " Reading\u{2026}"
            } else {
                " No changes"
            };
            lines.push(Line::from(Span::styled(note, Style::default().fg(dim_fg))));
            targets.push(None);
        }
        // HEAD's other commits, as the unpushed ones but with the date
        // dimmed at the right; `+` on the count while there's more to read.
        let history = &changes.history;
        if history.is_shown() {
            let count = history.commits.len();
            let more = if history.done { "" } else { "+" };
            lines.push(Line::from(Span::styled(
                fit_name(&format!(" History ({count}{more})"), width),
                header_style,
            )));
            targets.push(None);
            let first = changes.rows.len() + changes.commits.len();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            for (n, entry) in history.commits.iter().enumerate() {
                let is_cursor = first + n == changes.selected;
                if is_cursor {
                    cursor_line = Some(lines.len());
                    header_above_cursor = n == 0;
                }
                let commit = &entry.commit;
                let date = relative_date(now, entry.time);
                // A space after the date, off the border.
                let room = width.saturating_sub(4);
                // The date only where the hash and subject keep 20 cells.
                let date_width = date.width() + 1;
                let with_date = room >= date_width + 20;
                let text_room = if with_date { room - date_width } else { room };
                let mut pieces = fit_pieces_head(
                    vec![
                        (format!("{} ", commit.short), true),
                        (commit.subject.clone(), false),
                    ],
                    text_room,
                );
                if with_date {
                    let used: usize = pieces.iter().map(|(text, _)| text.width()).sum();
                    let pad = " ".repeat(text_room.saturating_sub(used) + 1);
                    pieces.push((format!("{pad}{date} "), true));
                }
                lines.push(row_line(TRIANGLE_CLOSED, file_fg, pieces, is_cursor));
                targets.push(Some(first + n));
            }
            let error_fg = if classic_style {
                classic::DIFF_REMOVED_FG
            } else {
                Color::Red
            };
            let note = match &history.error {
                Some(err) => Some((format!(" {err}"), error_fg)),
                None if history.is_reading() => Some((" Reading\u{2026}".to_string(), dim_fg)),
                None => None,
            };
            if let Some((note, fg)) = note {
                lines.push(Line::from(Span::styled(
                    fit_name(&note, width),
                    Style::default().fg(fg),
                )));
                targets.push(None);
            }
        }
    }

    // Scrolled only as far as the cursor needs, its group's header kept in
    // sight above the group's first row.
    let height = usize::from(list_area.height);
    changes.shown_height.set(height);
    let mut offset = offset_cell.get();
    if let Some(top) = pane.wheel_top {
        // Scrolled by the wheel: shown from there, cursor or not.
        offset = top;
    } else if let Some(at) = cursor_line {
        let top = if header_above_cursor { at - 1 } else { at };
        if top < offset {
            offset = top;
        } else if at >= offset + height {
            offset = at + 1 - height;
        }
    }
    let max_offset = lines.len().saturating_sub(height);
    offset = offset.min(max_offset);
    offset_cell.set(offset);
    let shown: Vec<Line> = lines.into_iter().skip(offset).take(height).collect();
    frame.render_widget(Paragraph::new(shown), list_area);
    let targets = targets.into_iter().skip(offset).take(height).collect();

    if show_footer {
        let text = status
            .map(|status| status.status_line(width))
            .unwrap_or_default();
        let style = Style::default().fg(file_fg);
        let line = if branch.is_some() {
            branch_status_line(text, branch_style(classic_style))
        } else {
            Line::raw(text)
        };
        let status = Paragraph::new(line)
            .style(style)
            .alignment(Alignment::Center);
        draw_pane_footer(frame, area, list_area, status, border_style);
    }
    PaneHits {
        rows: list_area,
        targets,
        headers: Vec::new(),
        title: title_rect(area, &shown_title),
        offset,
        max_offset,
        wheel_step: WHEEL_LINES,
        ..PaneHits::default()
    }
}

/// How long ago `then` was at `now` (both in seconds since the Unix
/// epoch), as git words it: `3 days ago`, `1 hour ago`; `just now` under
/// a minute, or for a date ahead of the clock.
pub fn relative_date(now: i64, then: i64) -> String {
    let secs = now.saturating_sub(then);
    if secs < 60 {
        return "just now".to_string();
    }
    let round = |n: i64, unit: i64| (n + unit / 2) / unit;
    let minutes = round(secs, 60);
    let hours = round(secs, 3600);
    let days = round(secs, 86_400);
    let (n, unit) = if secs < 90 * 60 {
        (minutes, "minute")
    } else if secs < 36 * 3600 {
        (hours, "hour")
    } else if days < 14 {
        (days, "day")
    } else if days < 70 {
        (round(days, 7), "week")
    } else if days < 365 {
        (round(days, 30), "month")
    } else {
        (round(days, 365), "year")
    };
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} {unit}{plural} ago")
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
/// at `lines` (counted from the list's left edge) — in the spaces between
/// Name, Size, Date and Time, or between Two Columns — from the header row down to
/// the bottom, teed into the top border (`┬`) and into the status divider
/// or bottom border (`┴`). Drawn over the already-rendered rows, keeping
/// each cell's colors (the cursor bar runs through them, as in NC).
fn draw_column_separators(
    frame: &mut Frame,
    area: Rect,
    list_area: Rect,
    header_area: Option<Rect>,
    lines: Vec<usize>,
    border_style: Style,
) {
    let top = header_area.map_or(list_area.y, |header| header.y);
    // The row just below the list: the status divider, or the bottom border
    // when there's no status line — `┴` either way.
    let bottom = list_area.y + list_area.height;
    let border_fg = border_style.fg.unwrap_or(Color::Reset);
    let right_edge = area.x + area.width.saturating_sub(1);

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
    (title_hit, text_hit): (&mut Rect, &mut Rect),
) {
    *text_hit = Rect::default();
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
    // A changed file shown as a binary one, not as its diff, says so on
    // the status bar.
    let changed_note = preview::changed_binary_note(source);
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
        preview::forget_diff_colours();
        draw_hex(
            frame,
            area,
            block,
            HexPlace {
                body: inner,
                footer: footer.then_some(border_style),
                note: changed_note,
            },
            &data,
            hex_top,
            classic_style,
        );
        return;
    }

    if let Some(path) = preview::picture_target(source, images.is_detected()) {
        crate::syntax::forget();
        preview::forget_diff_colours();
        let note = changed_note.map(str::to_string);
        let block = match &note {
            Some(note) if !footer => block.title_bottom(Line::from(note.clone()).right_aligned()),
            _ => block,
        };
        frame.render_widget(block, area);
        if footer {
            draw_preview_footer(frame, area, inner, note, border_style, classic_style);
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
    let find = find.filter(|find| preview::text_target(source).as_ref() == Some(&find.target));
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
    let mut diff_coloured = false;
    let content = preview::build_preview(source);
    // What the status bar (or the bottom border) says of it, as much as
    // fits between the corners.
    let mut parts = preview_status(&content);
    parts.extend(changed_note.map(str::to_string));
    let status = fit_status(&parts, area.width.saturating_sub(2) as usize);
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
            let (text_lines, classes) = match &content {
                PreviewContent::Text(lines) => (lines.as_slice(), None),
                PreviewContent::Diff(diff) => {
                    (diff.lines.as_slice(), Some(diff.classes.as_slice()))
                }
                _ => (&[][..], None),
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
            // A text file's cells, right of the numbers, for the mouse to
            // select in (a diff has no selection).
            if matches!(content, PreviewContent::Text(_)) {
                *text_hit = Rect {
                    x: inner.x + gutter as u16,
                    width: cols as u16,
                    ..inner
                };
            }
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
            // A diff's, of the code in its lines, worked out once for the
            // whole diff.
            let diff_colours = match &content {
                PreviewContent::Diff(diff) if syntax => {
                    diff_coloured = true;
                    preview::diff_syntax_name(source)
                        .and_then(|name| preview::diff_colours(diff, &name))
                }
                _ => None,
            };
            let plain_style = |line: usize, col: usize| {
                colours
                    .as_ref()
                    .and_then(|colours| colours.category(line, col))
                    .map_or(text_style, |category| syntax_style(category, classic_style))
            };
            let find_style = |line: usize, col: usize| {
                if let Some(classes) = classes {
                    let class = classes[line];
                    let style = diff_line_style(class, classic_style, text_style);
                    // Only the lines left as they were take the code's
                    // colours: added and removed ones stay all green or red.
                    if class != crate::git_diff::LineClass::Context {
                        return style;
                    }
                    let category = diff_colours
                        .as_ref()
                        .and_then(|colours| colours.get(line))
                        .and_then(|spans| crate::syntax::category_at(spans, col));
                    return match category {
                        Some(category) => over_diff(style, syntax_style(category, classic_style)),
                        None => style,
                    };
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
                    // The numbers read the same on every line.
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
    if !diff_coloured {
        preview::forget_diff_colours();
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
    /// What else the status says first: a changed file's "modified
    /// (binary)".
    note: Option<&'static str>,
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
    let fits = |text: &str| text.chars().count() + 2 <= area.width as usize;
    // A changed file's note first, if there's room for both.
    let position = match place.note {
        Some(note) if fits(&format!("{note} \u{b7} {position}")) => {
            format!("{note} \u{b7} {position}")
        }
        _ => position,
    };
    let fits = fits(&position);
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
/// removed red, hunk headers cyan, file headers bold, notes dimmed. The
/// readable view's lines look the same, without the `+`/`-`; its
/// separators take the hunk headers' colour.
fn diff_line_style(
    class: crate::git_diff::LineClass,
    classic_style: bool,
    text_style: Style,
) -> Style {
    use crate::git_diff::LineClass;
    let fg = |default: Color, classic: Color| {
        Style::default().fg(if classic_style { classic } else { default })
    };
    match class {
        LineClass::FileHeader => text_style.add_modifier(Modifier::BOLD),
        LineClass::Hunk | LineClass::Separator => fg(Color::Cyan, classic::DIFF_HUNK_FG),
        LineClass::Added => fg(Color::Green, classic::DIFF_ADDED_FG),
        LineClass::Removed => fg(Color::Red, classic::DIFF_REMOVED_FG),
        LineClass::Context => text_style,
        // Notes ("Binary file differs", "\ No newline at end of file")
        // are there to be read: grey, not the faint `DarkGray`.
        LineClass::Note => fg(Color::Gray, classic::DIFF_NOTE_FG),
    }
}

/// A syntax colour (`syntax`) on a diff's line styled `line`: its colour
/// for the text, keeping the line's background and its text colour where
/// the syntax has none of its own (`Reset`, the plain text's) or one that
/// would vanish on that background.
fn over_diff(line: Style, syntax: Style) -> Style {
    let fg = match syntax.fg {
        Some(Color::Reset) | None => line.fg,
        Some(fg) if line.bg == Some(fg) => line.fg,
        fg => fg,
    };
    Style { fg, ..line }.add_modifier(syntax.add_modifier)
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

/// The bracket at the editor's cursor and its partner: a tint behind them
/// (lighter than the cursor-line band, which leaves it be) and bold, the
/// text keeping its own colour. Quiet next to the selection and the find
/// matches, which win over it.
fn matching_bracket_style(classic_style: bool) -> Style {
    let bg = if classic_style {
        classic::MATCHING_BRACKET_BG
    } else {
        MATCHING_BRACKET_BG
    };
    Style::default().bg(bg).add_modifier(Modifier::BOLD)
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
pub(crate) const SELECTION_BG: Color = MARKED_FG;

/// The band behind the editor's cursor line, with the terminal's colours: a
/// dark grey, just off a dark background (fixed, as `DarkGray` is far too
/// strong in many themes).
const CURRENT_LINE_BG: Color = Color::Rgb(0x30, 0x30, 0x30);

/// Behind the bracket at the editor's cursor and its partner, with the
/// terminal's colours: a grey a few steps up from the cursor-line band, so
/// it shows on it too, still dark enough under the theme's light text.
const MATCHING_BRACKET_BG: Color = Color::Rgb(0x55, 0x55, 0x55);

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
    // Without the keyboard (a click gave it to the file list), framed like an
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
    // An untitled text has no path to copy, nor one with a title of its
    // own instead (Rename Selected's list), which reads from the left.
    let title_hit = if editor.untitled || editor.title.is_some() {
        Rect::default()
    } else {
        labelled_title_rect(area, &title, label)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style);
    let mut block = match &editor.title {
        Some(own) => titled_from_the_left(block, own, label, area.width),
        None => titled_with_label(block, &title, label, area.width),
    };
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
    let brackets = editor.bracket_pair(syntax);
    let text_look = (look, &colours, classic_style);
    let lines: Vec<Line> = rows
        .iter()
        .map(|row| editor_row_line(editor, row, text_area.width as usize, text_look, brackets))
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

/// `titled_with_label` for a title that isn't a path: cut at the right
/// (`Rename 5 items: one na…`), as text is read from the left.
fn titled_from_the_left<'a>(
    block: Block<'a>,
    title: &str,
    label: &'a str,
    width: u16,
) -> Block<'a> {
    let inside = width.saturating_sub(2) as usize;
    let label_width = label.chars().count();
    let (room, with_label) = if inside >= label_width + 1 + MIN_TITLE_PATH {
        (inside - label_width - 1, true)
    } else {
        (inside, false)
    };
    let mut fitted = String::new();
    let mut used = 0;
    let full = Span::raw(title).width() <= room;
    for c in title.chars() {
        let w = Span::raw(c.to_string()).width();
        if used + w + usize::from(!full) > room {
            break;
        }
        used += w;
        fitted.push(c);
    }
    if !full && room > 0 {
        fitted.push('…');
    }
    let block = block.title(fitted);
    if with_label {
        block.title_top(Line::from(label).right_aligned())
    } else {
        block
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
/// `classic_style`), the bracket at the cursor and its partner (`brackets`)
/// marked under it.
fn editor_row_line(
    editor: &Editor,
    row: &ScreenRow,
    cols: usize,
    (look, colours, classic_style): (EditorLook, &crate::syntax::Visible, bool),
    brackets: Option<(Pos, Pos)>,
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
            let style = colours
                .category(row.line, col)
                .map_or(look.text, |category| {
                    look.text.patch(syntax_style(category, classic_style))
                });
            let pos = Pos::new(row.line, col);
            if brackets.is_some_and(|(at, partner)| at == pos || partner == pos) {
                style.patch(matching_bracket_style(classic_style))
            } else {
                style
            }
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

/// A work tree's branch, wherever it's named (the pane's status row,
/// the Changes view's title and status row): Norton Commander's yellow on
/// the classic blue, the terminal's yellow otherwise, bold either way.
fn branch_style(classic_style: bool) -> Style {
    if classic_style {
        Style::default().fg(classic::MENU_BAR_HOTKEY_FG)
    } else {
        Style::default().fg(Color::Yellow)
    }
    .add_modifier(Modifier::BOLD)
}

/// The Changes view's title as shown (`name (branch)`, maybe cut short at
/// its start with `…`) with the branch in `branch_style`; the name and the
/// brackets stay plain.
fn branch_title_line(shown: &str, branch: Option<&str>, branch_style: Style) -> Line<'static> {
    let Some(branch) = branch.filter(|branch| !branch.is_empty()) else {
        return Line::raw(shown.to_string());
    };
    let Some(rest) = shown.strip_suffix(')') else {
        return Line::raw(shown.to_string());
    };
    let (head, styled) = if let Some(head) = rest.strip_suffix(branch) {
        (head, branch)
    } else if let Some(tail) = rest.strip_prefix('\u{2026}')
        && branch.ends_with(tail)
    {
        // Cut into the branch itself: what's left of it.
        ("\u{2026}", tail)
    } else {
        return Line::raw(shown.to_string());
    };
    Line::from(vec![
        Span::raw(head.to_string()),
        Span::styled(styled.to_string(), branch_style),
        Span::raw(")"),
    ])
}

/// A work tree's status row with its branch (and ↑/↓ counts) in
/// `branch_style`: the `git: ` label and the counters stay plain.
fn branch_status_line(text: String, branch_style: Style) -> Line<'static> {
    let (prefix, rest) = match text.strip_prefix(crate::git::GIT_PREFIX) {
        Some(rest) => (crate::git::GIT_PREFIX, rest),
        None => ("", text.as_str()),
    };
    let (branch, counters) = match rest.find(crate::git::SEPARATOR) {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    Line::from(vec![
        Span::raw(prefix.to_string()),
        Span::styled(branch.to_string(), branch_style),
        Span::raw(counters.to_string()),
    ])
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
        (false, false, true) => &[
            "Ctrl+S Save  Esc Done  F4 Full screen ",
            "Ctrl+S Save  Esc Done ",
            "Esc Done ",
        ],
        (false, false, false) => &[
            "Ctrl+S Save  Esc Close  F4 Full screen ",
            "Ctrl+S Save  Esc Close ",
            "Esc Close ",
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
mod tests;
