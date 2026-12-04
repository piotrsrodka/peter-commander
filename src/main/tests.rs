use super::*;

#[cfg(target_os = "linux")]
#[test]
fn next_image_skips_dirs_and_other_files() {
    let entry = |name: &str, is_dir: bool| pane::Entry {
        name: name.to_string(),
        depth: 0,
        is_dir,
        size: 0,
        modified: None,
        is_executable: false,
    };
    let entries = [
        entry("..", true),
        entry("a.jpg", false),
        entry("dir.png", true),
        entry("b.txt", false),
        entry("c.PNG", false),
        entry("d.webp", false),
    ];
    assert_eq!(next_image(&entries, 1, true), Some(4));
    assert_eq!(next_image(&entries, 4, true), Some(5));
    assert_eq!(next_image(&entries, 4, false), Some(1));
    assert_eq!(next_image(&entries, 5, true), None);
    assert_eq!(next_image(&entries, 1, false), None);
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

fn run(left: Option<&str>, right: Option<&str>) -> CliRequest {
    CliRequest::Run {
        left: left.map(OsString::from),
        right: right.map(OsString::from),
    }
}

#[test]
fn no_arguments_starts_the_ui() {
    assert_eq!(parse_args(args(&[])), run(None, None));
}

#[test]
fn version_and_help_flags_are_recognised() {
    for flag in ["-V", "-v", "--version", "-version"] {
        assert_eq!(parse_args(args(&[flag])), CliRequest::Version, "{flag}");
    }
    assert_eq!(parse_args(args(&["-h"])), CliRequest::Help);
    assert_eq!(parse_args(args(&["--help"])), CliRequest::Help);
}

#[test]
fn flags_win_over_directories() {
    assert_eq!(parse_args(args(&["~/a", "-v"])), CliRequest::Version);
    assert_eq!(parse_args(args(&["--nope", "-h"])), CliRequest::Help);
}

#[test]
fn bare_version_is_a_directory() {
    assert_eq!(parse_args(args(&["version"])), run(Some("version"), None));
}

#[test]
fn up_to_two_directories_fill_left_then_right() {
    assert_eq!(parse_args(args(&["."])), run(Some("."), None));
    assert_eq!(parse_args(args(&["a", "b"])), run(Some("a"), Some("b")));
    assert!(matches!(
        parse_args(args(&["a", "b", "c"])),
        CliRequest::Invalid(_)
    ));
}

#[test]
fn unknown_options_are_rejected() {
    assert_eq!(
        parse_args(args(&["-x"])),
        CliRequest::Invalid("unknown option '-x'".into())
    );
    // A lone "-" isn't an option; it's treated as a (nonexistent) dir.
    assert_eq!(parse_args(args(&["-"])), run(Some("-"), None));
}

#[test]
fn resolve_dir_accepts_directories_only() {
    let tmp = std::env::temp_dir().join(format!("pc-resolve-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let file = tmp.join("file.txt");
    std::fs::write(&file, "x").unwrap();

    assert_eq!(resolve_dir(&tmp), Ok(tmp.canonicalize().unwrap()));
    assert!(
        resolve_dir(&file)
            .unwrap_err()
            .contains("is not a directory")
    );
    assert!(
        resolve_dir(&tmp.join("missing"))
            .unwrap_err()
            .starts_with("cannot open")
    );

    std::fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn version_text_matches_the_package() {
    assert_eq!(
        version_text(),
        format!("peter-commander {}", env!("CARGO_PKG_VERSION"))
    );
}

/// An app with the left pane on a fresh directory holding `a.txt`
/// (`text`), selected — and, with `edit`, open in the editor.
fn app_on_a_file(name: &str, text: &str, edit: bool) -> (App, PathBuf) {
    let dir = fs_ops::test_dir(&format!("pc_test_main_{name}"));
    std::fs::write(dir.join("a.txt"), text).unwrap();
    let mut app = App::new().unwrap();
    app.left = pane::Pane::new(dir.clone(), false).unwrap();
    app.left.select_name("a.txt");
    app.active = app::Side::Left;
    if edit {
        app.run_action(Action::Edit).unwrap();
        assert!(app.editor.is_some());
    }
    (app, dir)
}

/// The keyboard to the file list beside the editor, as a click on the list
/// gives it (Tab in the editor indents).
fn to_the_list(app: &mut App) {
    app.set_list_focus(true);
    assert!(app.list_focus);
}

fn press(app: &mut App, code: KeyCode) {
    handle_key(app, code, KeyModifiers::NONE).unwrap();
}

/// With the quick view's keys: F3 switches hex and text, F5 asks
/// where to go in hex, Ctrl+F says hex has no find yet; Shift+F4 is
/// still New File, and F4 edits, as it does without the keys.
#[test]
fn f3_and_f5_with_the_quick_view_keys_are_hex_and_goto() {
    let (mut app, dir) = app_on_a_file("hex_keys", "kot\n", false);
    app.builtin_editor = true;
    press(&mut app, KeyCode::F(3));
    app.sync_preview_scroll();
    press(&mut app, KeyCode::Tab);
    assert!(app.quick_view && app.preview_focus);
    assert!(!app.preview_shows_hex());
    press(&mut app, KeyCode::F(3));
    assert!(app.quick_view, "F3 inside: hex, not closed");
    assert!(app.preview_shows_hex() && app.editor.is_none());
    ctrl(&mut app, 'f');
    assert!(app.error_dialog.take().unwrap().contains("not yet"));
    assert!(app.quick_search.is_none());
    press(&mut app, KeyCode::F(5));
    assert!(matches!(
        app.dialog,
        Dialog::TextInput {
            kind: app::TextInputKind::Goto,
            ..
        }
    ));
    press(&mut app, KeyCode::Esc);
    handle_key(&mut app, KeyCode::F(4), KeyModifiers::SHIFT).unwrap();
    assert!(matches!(
        app.dialog,
        Dialog::TextInput {
            kind: app::TextInputKind::NewFile,
            ..
        }
    ));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(3));
    assert!(!app.preview_shows_hex(), "F3 again: text");
    assert!(app.quick_view);
    // F5 in text is Copy, which the quick view rules out.
    press(&mut app, KeyCode::F(5));
    assert!(matches!(app.dialog, Dialog::None));
    assert!(app.error_dialog.take().unwrap().contains("Copy needs"));
    // A click on the F3 tile does what F3 does.
    let tile = |x| ratatui::layout::Rect::new(x, 23, 7, 1);
    app.fn_key_tiles = vec![(tile(16), Some(Action::View))];
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 17, 23);
    assert!(app.quick_view && app.preview_shows_hex());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// F4 with the quick view's keys edits the file shown, in hex too, as
/// F4 in the panel does; closing the editor brings the view back.
#[test]
fn f4_with_the_quick_view_keys_edits_the_file_shown() {
    for hex in [false, true] {
        let (mut app, dir) = app_on_a_file("preview_f4_edit", "kot\n", false);
        app.builtin_editor = true;
        press(&mut app, KeyCode::F(3));
        app.sync_preview_scroll();
        press(&mut app, KeyCode::Tab);
        if hex {
            press(&mut app, KeyCode::F(3));
            assert!(app.preview_shows_hex());
        }
        press(&mut app, KeyCode::F(4));
        let editor = app.editor.as_ref().expect("F4 edits");
        assert_eq!(editor.path, dir.join("a.txt"));
        assert!(!app.quick_view);
        app.run_action(Action::Close).unwrap();
        assert!(app.editor.is_none());
        assert!(app.quick_view && app.preview_focus, "the view is back");
        std::fs::remove_dir_all(&dir).unwrap();
    }
    // The external editor, set so: asked for, as from the panel.
    let (mut app, dir) = app_on_a_file("preview_f4_external", "kot\n", false);
    app.builtin_editor = false;
    press(&mut app, KeyCode::F(3));
    app.sync_preview_scroll();
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::F(4));
    assert!(app.editor.is_none());
    assert!(matches!(
        app.external_request,
        Some(app::ExternalRequest::Edit(ref path)) if *path == dir.join("a.txt")
    ));
    std::fs::remove_dir_all(&dir).unwrap();
}

fn mkdir_field(app: &App) -> String {
    match &app.dialog {
        Dialog::TextInput { field, .. } => field.text().to_string(),
        _ => panic!("no MkDir dialog"),
    }
}

#[test]
fn file_pack_opens_pack_and_its_keys_pick_the_format() {
    let (mut app, dir) = app_on_a_file("pack_keys", "text", false);
    // Pack is in the File menu only: Alt+F5 is F5, Copy, like the
    // other Alt+F-keys without a meaning of their own.
    assert_eq!(Action::Pack.shortcut(), None);
    handle_key(&mut app, KeyCode::F(5), KeyModifiers::ALT).unwrap();
    assert!(matches!(&app.dialog, Dialog::Transfer(t) if t.kind == app::DialogKind::Copy));
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.dialog, Dialog::None));
    app.open_menu_at(0);
    let items = app.menu_bar()[0].items;
    app.menu_item = items.iter().position(|&a| a == Action::Pack).unwrap();
    press(&mut app, KeyCode::Enter);
    let name = |app: &App| match &app.dialog {
        Dialog::Pack(pack) => pack.field.text().to_string(),
        _ => panic!("no Pack dialog"),
    };
    assert_eq!(name(&app), "a.txt.zip");
    // Typing goes to the name; Down to the formats, where Right picks
    // the next one; Up goes back to the name, where Left moves the
    // cursor.
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(name(&app), "a.txt.zipx");
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    assert_eq!(name(&app), "a.txt.tar.gz");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Char('Z'));
    assert_eq!(name(&app), "a.txt.tar.gZz");
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.dialog, Dialog::None));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_paste_onto_the_command_line_never_runs_it() {
    let (mut app, dir) = app_on_a_file("paste_command", "", false);
    handle_paste(&mut app, "ls\n");
    assert_eq!(app.command_line.text(), "ls");
    assert!(app.error_dialog.is_none(), "one line: nothing to say");
    assert!(app.external_request.is_none());

    app.command_line.clear();
    handle_paste(&mut app, "ls\r\nrm x\n");
    assert_eq!(app.command_line.text(), "ls");
    assert!(app.external_request.is_none());
    assert!(app.error_dialog_is_notice);
    assert!(app.error_dialog.take().unwrap().contains("1 of 2 lines"));

    app.command_line.clear();
    handle_paste(&mut app, "echo\ta\u{1b}b");
    assert_eq!(app.command_line.text(), "echo ab");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_paste_into_a_dialog_field_takes_its_first_line() {
    let (mut app, dir) = app_on_a_file("paste_dialog", "", false);
    app.request_mkdir();
    handle_paste(&mut app, "nowy\nkatalog\n");
    assert_eq!(mkdir_field(&app), "nowy");
    assert!(app.error_dialog.is_some());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_paste_into_the_editor_keeps_its_lines_and_a_dialog_without_a_field_ignores_it() {
    let (mut app, dir) = app_on_a_file("paste_editor", "", true);
    handle_paste(&mut app, "one\ntwo\n");
    assert_eq!(app.editor.as_ref().unwrap().lines(), ["one", "two", ""]);
    assert!(app.error_dialog.is_none());

    press(&mut app, KeyCode::Esc);
    assert!(app.dialog_is_unsaved_changes());
    handle_paste(&mut app, "three");
    assert_eq!(app.editor.as_ref().unwrap().lines(), ["one", "two", ""]);
    assert!(app.dialog_is_unsaved_changes());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_unsaved_prompt_takes_the_keys_before_the_editor() {
    let (mut app, dir) = app_on_a_file("unsaved_keys", "x", true);
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog_is_unsaved_changes());
    // Typed with the prompt up, a letter reaches neither it nor the text.
    press(&mut app, KeyCode::Char('z'));
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.dialog, Dialog::None));
    let editor = app.editor.as_ref().expect("Esc cancels: still editing");
    assert_eq!(editor.lines(), ["yx"]);
    assert!(editor.is_modified());

    // Esc, Right to Don't Save, Enter: closed, the file untouched.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(app.editor.is_none());
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"x");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn altgr_letters_type_into_dialog_fields_in_every_disguise() {
    let (mut app, dir) = app_on_a_file("altgr_dialog", "", false);
    app.request_mkdir();
    for modifiers in [
        KeyModifiers::NONE,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ] {
        handle_key(&mut app, KeyCode::Char('ó'), modifiers).unwrap();
    }
    // Alt+ASCII and Ctrl+letter stay shortcuts, not text.
    handle_key(&mut app, KeyCode::Char('x'), KeyModifiers::ALT).unwrap();
    handle_key(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL).unwrap();
    assert_eq!(mkdir_field(&app), "óóó");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    let event = MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(app, event).unwrap();
}

#[test]
fn the_mouse_places_the_cursor_in_the_editor_and_drags_select() {
    let (mut app, dir) = app_on_a_file("editor_mouse", "hello\nworld\n", true);
    // As drawn: the text from (41, 2), 30 by 10 cells.
    app.editor_area = ratatui::layout::Rect::new(40, 1, 32, 14);
    app.editor_text_area = ratatui::layout::Rect::new(41, 2, 30, 10);
    app.menu_bar_tiles = vec![(ratatui::layout::Rect::new(1, 0, 6, 1), 1)];
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let cursor = |app: &App| app.editor.as_ref().unwrap().cursor();

    mouse(&mut app, down, 43, 3);
    assert_eq!(cursor(&app), editor::Pos::new(1, 2));
    // Dragged past the text area's left and top edges: held to them.
    mouse(&mut app, drag, 5, 0);
    assert_eq!(cursor(&app), editor::Pos::new(0, 0));
    assert_eq!(
        app.editor.as_ref().unwrap().selected_text().as_deref(),
        Some("hello\nwo")
    );
    // Far right and below: the end of the text.
    mouse(&mut app, drag, 79, 23);
    assert_eq!(cursor(&app), editor::Pos::new(1, 5));
    // Outside the text, a press only counts on the menu bar.
    mouse(&mut app, down, 79, 23);
    assert_eq!(cursor(&app), editor::Pos::new(1, 5));
    mouse(&mut app, down, 2, 0);
    assert!(app.menu_open);
    assert_eq!(app.menu_category, 1);
    app.close_menu();

    // With the find bar open, clicks leave the found text selected.
    mouse(&mut app, down, 41, 2);
    handle_key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL).unwrap();
    for c in "wor".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let found = app.editor.as_ref().unwrap().selection();
    mouse(&mut app, down, 45, 2);
    mouse(&mut app, drag, 46, 3);
    assert_eq!(app.editor.as_ref().unwrap().selection(), found);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn left_and_right_scroll_an_unwrapped_preview_with_the_focus_on_it() {
    let (mut app, dir) = app_on_a_file("preview_keys", &"x".repeat(100), false);
    app.run_action(Action::View).unwrap();
    app.preview_visible_width = 38;
    app.wrap_lines = false;
    press(&mut app, KeyCode::Right);
    assert_eq!(app.preview_scroll_x, 0, "the listing has the focus");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.preview_scroll_x, 8);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.preview_scroll_x, 4);
    // Home stays "to the top", as before.
    press(&mut app, KeyCode::Home);
    assert_eq!((app.preview_scroll, app.preview_scroll_x), (0, 4));
    app.wrap_lines = true;
    press(&mut app, KeyCode::Right);
    assert_eq!(
        app.preview_scroll_x, 4,
        "wrapped text doesn't scroll sideways"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// On a screen too short for the menu and F-key bars, clicks go by
/// what's drawn: nothing on the top or bottom row, until the menu is
/// opened over the panes, and then its bar and items take clicks.
#[test]
fn clicks_on_a_screen_without_the_bars() {
    let (mut app, dir) = app_on_a_file("short_clicks", "x\n", false);
    let draw_at = |app: &mut App, height| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, height)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    };
    let draw = |app: &mut App| draw_at(app, 10);
    let down = MouseEventKind::Down(MouseButton::Left);
    // Taller first, so there were bars to click before the screen shrank.
    draw_at(&mut app, 12);
    let quit = |app: &App, row| {
        app.fn_key_tiles.iter().any(|(rect, action)| {
            rect.contains(Position::new(76, row)) && *action == Some(Action::Quit)
        })
    };
    assert!(quit(&app, 11));
    draw(&mut app);
    assert!(app.fn_key_tiles.is_empty());
    // Row 0 is the panes' top border (its corner: no path there to
    // copy), the last row the command line.
    mouse(&mut app, down, 0, 0);
    assert!(!app.menu_open);
    mouse(&mut app, down, 76, 9);
    assert!(!app.menu_open && matches!(app.dialog, Dialog::None));
    assert!(!app.should_quit);

    app.open_menu();
    draw(&mut app);
    // "Options" on the bar drawn over the top row.
    let (options, _) = app.menu_bar_tiles[1];
    mouse(&mut app, down, options.x + 1, 0);
    assert!(app.menu_open);
    assert_eq!(app.menu_category, 1);
    draw(&mut app);
    let (settings, _) = app.menu_item_tiles[0];
    mouse(&mut app, down, settings.x + 1, settings.y);
    assert!(!app.menu_open);
    assert!(app.dialog_is_settings());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A menu cut short by the screen takes clicks on the items it shows,
/// scrolled: the bottom row is the last item once the menu has
/// scrolled down to it.
#[test]
fn clicks_on_a_scrolled_menu_go_to_the_items_shown() {
    let (mut app, dir) = app_on_a_file("scrolled_menu_clicks", "x\n", false);
    let draw = |app: &mut App| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 10)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    };
    let down = MouseEventKind::Down(MouseButton::Left);
    // The right pane on the same directory, the left one active.
    app.right = pane::Pane::new(dir.clone(), false).unwrap();
    std::fs::write(dir.join("b.txt"), "").unwrap();
    // Right, last on the bar, opened by a click on its title; from Full
    // up, Up wraps to Re-read at the bottom.
    let right = app.menu_bar().len() - 1;
    app.open_menu();
    draw(&mut app);
    let (title, category) = *app.menu_bar_tiles.last().unwrap();
    assert_eq!(category, right);
    mouse(&mut app, down, title.x + 1, title.y);
    assert!(app.menu_open && app.menu_category == right);
    assert_eq!(app.menu_item, 0);
    app.menu_up();
    draw(&mut app);
    let items = app.menu_bar()[right].items;
    assert_eq!(app.menu_item_tiles.len(), 7);
    let (bottom, idx) = *app.menu_item_tiles.last().unwrap();
    assert_eq!(
        (bottom.y, items[idx]),
        (8, Action::Pane(app::Side::Right, menu::PaneItem::Reread))
    );
    // The top row shows what's scrolled there, not the menu's first item.
    let (top, idx) = app.menu_item_tiles[0];
    assert_eq!(top.y, 2);
    assert_eq!(idx, app.menu_view[app.menu_view.len() - 7]);
    assert_ne!(items[idx], items[0]);
    // Re-read lists the right pane anew, and only that one.
    let listed = |pane: &pane::Pane| pane.entries.iter().any(|e| e.name == "b.txt");
    assert!(!listed(&app.right) && !listed(&app.left));
    mouse(&mut app, down, bottom.x + 1, bottom.y);
    assert!(!app.menu_open);
    assert!(matches!(app.dialog, Dialog::None));
    assert!(listed(&app.right) && !listed(&app.left));
    assert_eq!(app.active, app::Side::Left);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The wheel over a menu taller than the screen moves its view a row
/// a notch, as far as it goes; the selection comes along to stay in
/// sight, drawing leaves the view where the wheel put it, and clicks go
/// to the items then shown.
#[test]
fn the_wheel_scrolls_a_menu_taller_than_the_screen() {
    let (mut app, dir) = app_on_a_file("wheel_menu", "x\n", false);
    let draw_at = |app: &mut App, height| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, height)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    };
    let draw = |app: &mut App| draw_at(app, 10);
    // Notches closer together than that are taken for one.
    let wheel = |app: &mut App, kind| {
        std::thread::sleep(std::time::Duration::from_millis(25));
        mouse(app, kind, 40, 5);
    };
    let tile_ids =
        |app: &App| -> Vec<usize> { app.menu_item_tiles.iter().map(|&(_, idx)| idx).collect() };

    // A menu that fits doesn't move.
    let left = app.menu_category_for('l').unwrap();
    app.open_menu_at(0);
    draw_at(&mut app, 24);
    let all = tile_ids(&app);
    wheel(&mut app, MouseEventKind::ScrollDown);
    draw_at(&mut app, 24);
    assert_eq!(tile_ids(&app), all);
    assert_eq!(app.menu_item, all[0]);

    // Left, 7 rows on 10: down a notch, the selection off the top
    // goes to the new top row.
    app.open_menu_at(left);
    draw(&mut app);
    let view = app.menu_view.clone();
    assert!(view.len() > 7);
    assert_eq!(tile_ids(&app), view[..7]);
    wheel(&mut app, MouseEventKind::ScrollDown);
    draw(&mut app);
    assert_eq!(tile_ids(&app), view[1..8]);
    assert_eq!(app.menu_item, view[1]);
    // A click on a row other than the selection runs what it shows:
    // the left pane's Time column off.
    let items = app.menu_bar()[left].items;
    let (row, idx) = app.menu_item_tiles[4];
    assert_eq!(idx, view[5]);
    assert_ne!(idx, app.menu_item);
    assert_eq!(
        items[idx],
        Action::Pane(app::Side::Left, menu::PaneItem::Time)
    );
    assert!(app.left.view.time);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        row.x + 1,
        row.y,
    );
    assert!(!app.menu_open);
    assert_eq!(app.menu_item, idx);
    assert!(!app.left.view.time && app.right.view.time);
    app.open_menu_at(left);
    draw(&mut app);
    wheel(&mut app, MouseEventKind::ScrollDown);
    draw(&mut app);
    assert_eq!(tile_ids(&app), view[1..8]);
    // Down to the end, and no further.
    for _ in 0..view.len() {
        wheel(&mut app, MouseEventKind::ScrollDown);
    }
    draw(&mut app);
    let end = view.len() - 7;
    assert_eq!(tile_ids(&app), view[end..]);
    // Up a notch: the selection, still in sight, stays.
    let selected = app.menu_item;
    wheel(&mut app, MouseEventKind::ScrollUp);
    draw(&mut app);
    assert_eq!(app.menu_item, selected);
    assert_eq!(tile_ids(&app), view[end - 1..view.len() - 1]);
    // The keyboard takes it from there.
    app.menu_up();
    draw(&mut app);
    assert!(tile_ids(&app).contains(&app.menu_item));

    // Down again to Re-read at the bottom, and a click on it.
    wheel(&mut app, MouseEventKind::ScrollDown);
    wheel(&mut app, MouseEventKind::ScrollDown);
    draw(&mut app);
    let items = app.menu_bar()[left].items;
    let (bottom, idx) = *app.menu_item_tiles.last().unwrap();
    assert_eq!(
        (bottom.y, items[idx]),
        (8, Action::Pane(app::Side::Left, menu::PaneItem::Reread))
    );
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        bottom.x + 1,
        bottom.y,
    );
    assert!(!app.menu_open);
    assert!(matches!(app.dialog, Dialog::None));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn clicking_the_f_key_bar_while_editing_does_what_the_editor_does() {
    let (mut app, dir) = app_on_a_file("editor_fn_clicks", "x\n", true);
    app.editor_text_area = ratatui::layout::Rect::new(41, 2, 30, 10);
    let tile = |x| ratatui::layout::Rect::new(x, 23, 7, 1);
    app.fn_key_tiles = vec![
        (tile(32), Some(Action::Copy)),
        (tile(24), Some(Action::Edit)),
    ];
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(&mut app, down, 33, 23);
    assert!(app.job.is_none() && matches!(app.dialog, Dialog::None));
    assert!(!app.editor.as_ref().unwrap().full_screen);
    mouse(&mut app, down, 25, 23);
    assert!(app.editor.as_ref().unwrap().full_screen);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The quick view of `a.txt` (holding `text`) open, the keyboard on it.
fn previewing(name: &str, text: &str) -> (App, PathBuf) {
    let (mut app, dir) = app_on_a_file(name, text, false);
    std::fs::write(dir.join("b.txt"), "kot b\n").unwrap();
    app.left.reload().unwrap();
    app.left.select_name("a.txt");
    press(&mut app, KeyCode::F(3));
    assert!(app.quick_view);
    app.sync_preview_scroll();
    app.preview_visible_lines = 10;
    app.preview_visible_width = 38;
    press(&mut app, KeyCode::Tab);
    assert!(app.preview_focus);
    (app, dir)
}

/// Ctrl+S is only the editor's Save: in the panels it does nothing, and
/// Settings, reached through F9 > Options, shows no key in the menu.
#[test]
fn ctrl_s_in_the_panels_does_nothing() {
    let (mut app, dir) = app_on_a_file("ctrl_s_panels", "x\n", false);
    ctrl(&mut app, 's');
    assert!(matches!(app.dialog, Dialog::None));
    assert!(!app.menu_open && app.editor.is_none());
    assert_eq!(app.command_line.text(), "", "not typed either");
    assert_eq!(app.menu_shortcut(Action::Settings), None);
    assert_eq!(Action::Settings.shortcut(), None);
    std::fs::remove_dir_all(&dir).unwrap();
    // Nor with the quick view's keyboard.
    let (mut app, dir) = previewing("ctrl_s_preview", "x\n");
    ctrl(&mut app, 's');
    assert!(matches!(app.dialog, Dialog::None));
    assert!(app.quick_view && app.editor.is_none());
    assert_eq!(app.command_line.text(), "");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn ctrl(app: &mut App, c: char) {
    handle_key(app, KeyCode::Char(c), KeyModifiers::CONTROL).unwrap();
}

fn preview_selection(app: &App) -> Option<(editor::Pos, editor::Pos)> {
    app.preview_find
        .as_ref()
        .and_then(|find| find.text.selection())
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// A click in quick search's box keeps the search; one anywhere else —
/// the menu bar, an F-key, a pane — ends it first.
#[test]
fn a_click_outside_the_quick_search_box_ends_the_search() {
    let (mut app, dir) = app_on_a_file("quick_search_clicks", "x\n", false);
    let draw = |app: &mut App| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    };
    let down = MouseEventKind::Down(MouseButton::Left);
    ctrl(&mut app, 'f');
    typed(&mut app, "a");
    draw(&mut app);
    let search = app.quick_search_box;
    assert!(search.width > 0);
    mouse(&mut app, down, search.x + 3, search.y + 1);
    assert_eq!(app.quick_search.as_deref(), Some("a"));
    // The menu bar: the menu opens, the search is over.
    mouse(&mut app, down, 3, 0);
    assert!(app.menu_open && app.quick_search.is_none());
    app.close_menu();
    // An F-key: F7's dialog, the search over.
    ctrl(&mut app, 'f');
    draw(&mut app);
    let (mkdir, _) = *app
        .fn_key_tiles
        .iter()
        .find(|(_, action)| *action == Some(Action::MkDir))
        .unwrap();
    mouse(&mut app, down, mkdir.x, mkdir.y);
    assert!(app.quick_search.is_none());
    assert!(matches!(app.dialog, Dialog::TextInput { .. }));
    app.cancel_dialog();
    // A pane.
    ctrl(&mut app, 'f');
    draw(&mut app);
    mouse(&mut app, down, 50, 5);
    assert!(app.quick_search.is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ctrl_g_toggles_the_changes_view_and_enter_and_esc_leave_it() {
    let base = std::env::temp_dir().join("pc_test_ctrl_g");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("src")).unwrap();
    std::fs::write(base.join("src/a.rs"), "x").unwrap();
    let mut app = App::new().unwrap();
    app.left = pane::Pane::new(base.clone(), false).unwrap();
    app.active = app::Side::Left;
    let mut status =
        git::parse_status(b"1 .M N... 1 1 1 a a src/a.rs\0? x\0? y\0# branch.head main\0");
    status.root = base.clone();
    app.left.git.set_view(&base, status, "");
    ctrl(&mut app, 'g');
    assert!(app.left.in_changes());
    press(&mut app, KeyCode::Esc);
    assert!(!app.left.in_changes());
    ctrl(&mut app, 'g');
    ctrl(&mut app, 'g');
    assert!(!app.left.in_changes());
    // Typed text and Enter: the command line comes first.
    ctrl(&mut app, 'g');
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Enter);
    assert!(fs_ops::is_same_path(app.left.real_dir(), &base.join("src")));
    assert_eq!(app.left.selected_entry().unwrap().name, "a.rs");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn enter_goes_into_an_unpushed_commit_and_out_and_f3_still_closes_on_one() {
    use git::test_repo::*;
    if !has_git() {
        return;
    }
    let name = "pc_test_keys_unpushed";
    let work = with_origin(name, &[("a.txt", "a\n")]);
    push(&work);
    std::fs::write(work.join("b.txt"), "b\n").unwrap();
    let hash = commit_all(&work, "Add b");
    std::fs::write(work.join("a.txt"), "dirty\n").unwrap();
    let mut app = App::new().unwrap();
    app.left = pane::Pane::new(work.clone(), false).unwrap();
    app.active = app::Side::Left;
    let fresh = git::query(&work).unwrap();
    app.left
        .git
        .set_view(&work, (*fresh.status).clone(), &fresh.prefix);
    ctrl(&mut app, 'g');
    let changes = |app: &App| app.left.changes.as_ref().unwrap().selected;
    assert_eq!(changes(&app), 0);
    // F3 on the changed file, then down onto the commit: F3 closes.
    press(&mut app, KeyCode::F(3));
    assert!(app.quick_view);
    press(&mut app, KeyCode::Down);
    assert_eq!(changes(&app), 1);
    press(&mut app, KeyCode::F(3));
    assert!(!app.quick_view);
    // Enter: into the commit; Enter on `..`: back, on it.
    press(&mut app, KeyCode::Enter);
    assert!(app.left.changes.as_ref().unwrap().commit.is_some());
    press(&mut app, KeyCode::Enter);
    let view = app.left.changes.as_ref().unwrap();
    assert!(view.commit.is_none());
    assert_eq!(view.selected_commit().unwrap().hash, hash);
    remove(name);
}

#[test]
fn ctrl_d_switches_the_diff_shown_either_side_having_the_keys() {
    let (mut app, dir) = app_on_a_file("ctrl_d_diff", "x\n", false);
    std::fs::write(dir.join("new.txt"), "one\n").unwrap();
    let mut status = git::parse_status(b"# branch.oid abc\0? new.txt\0");
    status.root = dir.clone();
    app.left.git.set_view(&dir, status, "");
    app.run_action(Action::GitChanges).unwrap();
    app.quick_view = true;
    let changes = app.left.changes.as_mut().unwrap();
    changes.selected = changes
        .rows
        .iter()
        .position(|row| row.path == "new.txt")
        .unwrap();
    assert!(app.left.readable_diff, "readable by default");
    ctrl(&mut app, 'd');
    assert!(!app.left.readable_diff && !app.right.readable_diff);
    assert!(app.command_line.is_empty(), "nothing typed");
    app.preview_focus = true;
    ctrl(&mut app, 'd');
    assert!(app.left.readable_diff);
    ctrl(&mut app, 'd');
    assert!(!app.left.readable_diff);
    assert!(app.readable_diffs, "the setting stays");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ctrl_g_on_the_preview_goes_to_a_line_and_on_the_listing_is_git_changes() {
    let text: String = (1..=40).map(|n| format!("{n}\n")).collect();
    let (mut app, dir) = previewing("preview_goto_line", &text);
    let asks_line = |app: &App| {
        matches!(
            app.dialog,
            Dialog::TextInput {
                kind: app::TextInputKind::GotoLine,
                ..
            }
        )
    };
    ctrl(&mut app, 'g');
    assert!(asks_line(&app));
    for c in "15".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.dialog, Dialog::None));
    // Off screen: line 15 (row 14) in the middle of the view.
    assert!(app.preview_visible_lines < 15);
    assert_eq!(app.preview_scroll, 14 - app.preview_visible_lines / 2);
    // The listing's keys: Ctrl+G is Git Changes, not Go to line.
    press(&mut app, KeyCode::Tab);
    ctrl(&mut app, 'g');
    assert!(!asks_line(&app));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ctrl_f_on_the_preview_finds_in_it_and_on_the_listing_searches_names() {
    let (mut app, dir) = previewing("preview_find_keys", "kot pies\nKOT\nkot\n");
    ctrl(&mut app, 'f');
    assert!(app.preview_find_bar_open());
    assert!(app.quick_search.is_none());
    typed(&mut app, "kot");
    assert_eq!(app.command_line.text(), "", "typing goes to the bar");
    let status = |app: &App| {
        app.preview_find
            .as_ref()
            .unwrap()
            .text
            .find
            .as_ref()
            .unwrap()
            .status()
    };
    assert_eq!(status(&app), "1/3");
    press(&mut app, KeyCode::F(3));
    assert_eq!(status(&app), "2/3");
    handle_key(&mut app, KeyCode::F(3), KeyModifiers::SHIFT).unwrap();
    handle_key(&mut app, KeyCode::F(3), KeyModifiers::SHIFT).unwrap();
    assert_eq!(status(&app), "3/3", "wraps backwards");
    // Enter keeps the match; F3 goes on with the bar closed.
    press(&mut app, KeyCode::Enter);
    assert!(!app.preview_find_bar_open());
    assert_eq!(preview_selection(&app).unwrap().0, editor::Pos::new(2, 0));
    press(&mut app, KeyCode::F(3));
    assert_eq!(preview_selection(&app).unwrap().0, editor::Pos::new(0, 0));
    assert!(app.quick_view, "F3 is Next here, not closing the view");
    // Esc in steps: the match first, then as before (the command line).
    app.command_line = crate::transfer::TextField::new("ls".to_string());
    press(&mut app, KeyCode::Esc);
    assert_eq!(preview_selection(&app), None);
    assert_eq!(app.command_line.text(), "ls");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.command_line.text(), "");
    // On the listing Ctrl+F is the quick search, and F3 closes the view.
    press(&mut app, KeyCode::Tab);
    ctrl(&mut app, 'f');
    assert!(app.quick_search.is_some());
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(3));
    assert!(!app.quick_view);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn esc_in_the_preview_find_bar_clears_everything() {
    let (mut app, dir) = previewing("preview_find_esc", "kot\n");
    ctrl(&mut app, 'f');
    typed(&mut app, "kot");
    assert!(preview_selection(&app).is_some());
    press(&mut app, KeyCode::Esc);
    assert!(!app.preview_find_bar_open());
    assert_eq!(preview_selection(&app), None);
    // Up/Down don't belong to the bar: they scroll the preview.
    ctrl(&mut app, 'f');
    press(&mut app, KeyCode::Down);
    assert!(app.preview_find_bar_open());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// F3 inside the quick view is another view (hex), not closing it:
/// Esc closes it, as does F3 from the panel (Tab).
#[test]
fn f3_on_the_preview_with_nothing_searched_is_hex_and_esc_closes_it() {
    let (mut app, dir) = previewing("preview_find_f3", "kot\n");
    assert!(!app.preview_next_mode());
    press(&mut app, KeyCode::F(3));
    assert!(app.quick_view && app.preview_shows_hex());
    press(&mut app, KeyCode::Esc);
    assert!(!app.quick_view && !app.preview_focus);
    // From the panel, F3 opens and closes it as before.
    press(&mut app, KeyCode::F(3));
    assert!(
        app.quick_view && !app.preview_shows_hex(),
        "as it comes again"
    );
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert!(!app.preview_focus);
    press(&mut app, KeyCode::F(3));
    assert!(!app.quick_view);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// F3 is Find Next while the match is on screen; once Esc lets go of
/// it (or on another file), F3 is Hex again, and Shift+F3 still
/// knows the query.
#[test]
fn another_previewed_file_drops_the_find_but_shift_f3_still_knows_the_query() {
    let (mut app, dir) = previewing("preview_find_other", "kot\nkot\n");
    ctrl(&mut app, 'f');
    typed(&mut app, "kot");
    press(&mut app, KeyCode::Enter);
    assert!(app.preview_f3_finds_next());
    press(&mut app, KeyCode::F(3));
    assert_eq!(
        preview_selection(&app),
        Some((editor::Pos::new(1, 0), editor::Pos::new(1, 3))),
        "F3: the next match"
    );
    assert!(!app.preview_shows_hex());
    press(&mut app, KeyCode::Esc);
    assert!(app.quick_view && preview_selection(&app).is_none());
    assert!(!app.preview_f3_finds_next());
    press(&mut app, KeyCode::F(3));
    assert!(app.preview_shows_hex(), "no match shown: F3 is Hex");
    press(&mut app, KeyCode::F(3));
    assert!(!app.preview_shows_hex());

    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Down);
    app.sync_preview_scroll();
    assert!(app.preview_find.is_none());
    press(&mut app, KeyCode::Tab);
    assert!(app.preview_next_mode() && !app.preview_f3_finds_next());
    handle_key(&mut app, KeyCode::F(3), KeyModifiers::SHIFT).unwrap();
    let find = app.preview_find.as_ref().unwrap();
    assert_eq!(find.target, dir.join("b.txt"));
    assert_eq!(
        find.text.selection(),
        Some((editor::Pos::new(0, 0), editor::Pos::new(0, 3)))
    );
    assert!(app.preview_f3_finds_next(), "and F3 goes on from there");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A changed file's diff in the quick view: F3 inside goes on to the
/// file's text (its tile says so), F4 edits the work-tree file.
#[test]
fn f3_and_f4_on_a_diff_in_the_quick_view() {
    let (mut app, dir) = app_on_a_file("preview_diff_keys", "x\n", false);
    app.builtin_editor = true;
    std::fs::write(dir.join("new.txt"), "one\n").unwrap();
    let mut status = git::parse_status(b"# branch.oid abc\0? new.txt\0");
    status.root = dir.clone();
    app.left.git.set_view(&dir, status, "");
    app.run_action(Action::GitChanges).unwrap();
    let changes = app.left.changes.as_mut().unwrap();
    changes.selected = changes
        .rows
        .iter()
        .position(|row| row.path == "new.txt")
        .unwrap();
    press(&mut app, KeyCode::F(3));
    assert!(app.quick_view);
    press(&mut app, KeyCode::Tab);
    assert!(app.preview_focus && !app.preview_can_hex());
    let f3 = menu::FN_KEYS.iter().find(|k| k.key == "F3").unwrap();
    assert_eq!(app.preview_fn_key(f3), Some(("Text", true)));
    press(&mut app, KeyCode::F(3));
    assert!(app.quick_view && app.preview_focus);
    assert!(
        preview::diff_request(&app.left).is_none(),
        "the file's text"
    );
    assert!(!app.preview_shows_hex());
    assert_eq!(app.preview_fn_key(f3), Some(("Hex", true)));
    press(&mut app, KeyCode::F(4));
    let editor = app.editor.as_ref().expect("F4 edits the file");
    assert!(fs_ops::is_same_path(&editor.path, &dir.join("new.txt")));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_preview_scrolls_to_the_match_down_and_sideways() {
    let mut text = "x\n".repeat(80);
    text.push_str(&format!("{}kot\n", " ".repeat(200)));
    for wrap in [false, true] {
        let (mut app, dir) = previewing("preview_find_scroll", &text);
        app.wrap_lines = wrap;
        ctrl(&mut app, 'f');
        typed(&mut app, "kot");
        if wrap {
            // Line 80 starts at row 80; its match is some rows on.
            assert!(app.preview_scroll > 80 - 9, "{}", app.preview_scroll);
            assert_eq!(app.preview_scroll_x, 0);
        } else {
            // Nine rows show above the bar; the match's on the last.
            assert_eq!(app.preview_scroll, 80 - 8);
            assert!(app.preview_scroll_x > 200 - 38 && app.preview_scroll_x <= 200);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn ctrl_f_on_a_preview_that_is_not_text_is_the_quick_search() {
    let (mut app, dir) = app_on_a_file("preview_find_dir", "", false);
    std::fs::create_dir(dir.join("sub")).unwrap();
    app.left.reload().unwrap();
    app.left.select_name("sub");
    press(&mut app, KeyCode::F(3));
    press(&mut app, KeyCode::Tab);
    ctrl(&mut app, 'f');
    assert!(app.preview_find.is_none());
    assert!(app.quick_search.is_some());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An editor open on `a.txt` (changed, not saved) beside a list of
/// `a.txt`, `b.txt` and `sub/`, the list's cursor on `a.txt`.
fn editing_beside_a_list(name: &str) -> (App, PathBuf) {
    let (mut app, dir) = app_on_a_file(name, "jeden\ndwa\n", true);
    std::fs::write(dir.join("b.txt"), "b\n").unwrap();
    std::fs::create_dir(dir.join("sub")).unwrap();
    app.left.reload().unwrap();
    app.left.select_name("a.txt");
    press(&mut app, KeyCode::Char('x'));
    assert!(app.editor.as_ref().unwrap().is_modified());
    (app, dir)
}

/// Every kind of key, with the modifiers that make a difference.
fn all_keys() -> Vec<(KeyCode, KeyModifiers)> {
    let none = KeyModifiers::NONE;
    let shift = KeyModifiers::SHIFT;
    let alt = KeyModifiers::ALT;
    let ctrl = KeyModifiers::CONTROL;
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    let mut keys = Vec::new();
    for n in 1..=10 {
        for m in [none, shift, alt] {
            keys.push((KeyCode::F(n), m));
        }
    }
    for c in ['a', 'Z', '1', ' ', '/', 'ą', 'ó', 'ł', 'Ż'] {
        for m in [none, shift, alt, altgr] {
            keys.push((KeyCode::Char(c), m));
        }
    }
    for c in 'a'..='z' {
        keys.push((KeyCode::Char(c), ctrl));
    }
    for code in [
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Insert,
        KeyCode::Delete,
        KeyCode::Backspace,
        KeyCode::Enter,
        KeyCode::Esc,
        KeyCode::Tab,
        KeyCode::BackTab,
    ] {
        for m in [none, shift, ctrl] {
            keys.push((code, m));
        }
    }
    for code in [KeyCode::Tab, KeyCode::BackTab, KeyCode::Enter] {
        keys.push((code, alt));
    }
    keys
}

/// Whatever a key opened, closed again — without answering anything.
fn settle(app: &mut App) {
    app.cancel_dialog();
    app.error_dialog = None;
    app.close_menu();
    app.help_open = false;
    app.logs_open = false;
    app.about_open = false;
    app.end_quick_search();
    app.external_request = None;
}

fn panes_snapshot(app: &App) -> String {
    format!(
        "{:?}",
        [&app.left, &app.right].map(|pane| (
            pane.shown_path(),
            pane.selected,
            {
                let mut marked: Vec<_> = pane.marked.iter().cloned().collect();
                marked.sort();
                marked
            },
            pane.sort_key,
            pane.sort_reversed,
            pane.hide_hidden,
        ))
    ) + &format!("{:?}{}", app.active, app.command_line.text())
}

/// `editing_beside_a_list`, with all a leaked key could show itself on:
/// something in the clipboard to paste, an indented line to unindent,
/// and a selection to copy, cut or type over.
fn matrix_fixture(name: &str) -> (App, PathBuf) {
    let (mut app, dir) = editing_beside_a_list(name);
    app.clipboard.copy("ZZZ".to_string());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Home);
    typed(&mut app, "    ");
    handle_key(&mut app, KeyCode::Right, KeyModifiers::SHIFT).unwrap();
    assert!(app.editor.as_ref().unwrap().selection().is_some());
    (app, dir)
}

/// What a key left open, by kind, before `settle` closes it.
fn opened(app: &App) -> String {
    let dialog = match &app.dialog {
        Dialog::None => "none".to_string(),
        Dialog::UnsavedChanges { .. } => "unsaved".to_string(),
        Dialog::Rename { src, .. } => format!("rename {}", src.display()),
        Dialog::TextInput { kind, .. } => format!("text {kind:?}"),
        Dialog::Settings { .. } => "settings".to_string(),
        Dialog::ConfirmQuit => "quit".to_string(),
        _ => "other dialog".to_string(),
    };
    format!(
        "{dialog}; external {}; menu {}; help {}",
        app.external_request.is_some(),
        if !app.menu_open {
            "closed"
        } else if app
            .menu_bar()
            .iter()
            .any(|category| category.title == "Edit")
        {
            "editor's"
        } else {
            "the panes'"
        },
        if app.help_open {
            app.help_page.to_string()
        } else {
            "closed".to_string()
        },
    )
}

#[test]
fn with_the_list_focused_no_key_reaches_the_editor() {
    for (code, modifiers) in all_keys() {
        let (mut app, dir) = matrix_fixture("route_list");
        to_the_list(&mut app);
        assert!(app.list_focus);
        let before = app.editor.as_ref().unwrap().snapshot();
        let clipboard = app.clipboard.paste();
        handle_key(&mut app, code, modifiers).unwrap();
        settle(&mut app);
        let editor = app.editor.as_ref().expect("the editor stays open");
        assert_eq!(editor.snapshot(), before, "{code:?} {modifiers:?}");
        assert_eq!(app.clipboard.paste(), clipboard, "{code:?} {modifiers:?}");
        // Only Tab, and F4 or Enter (which edits a text file as F4
        // does) on the edited file, give the keyboard back.
        // (Esc, F3, F10 and Ctrl+Q ask about the editor's changes —
        // answered with Cancel here — and the editor stays as it was.)
        let back = code == KeyCode::Tab
            || code == KeyCode::F(4) && !modifiers.contains(KeyModifiers::SHIFT)
            || code == KeyCode::Enter;
        assert_eq!(app.list_focus, !back, "{code:?} {modifiers:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
    // A paste too.
    let (mut app, dir) = matrix_fixture("route_list_paste");
    to_the_list(&mut app);
    let before = app.editor.as_ref().unwrap().snapshot();
    handle_paste(&mut app, "ls -l");
    assert_eq!(app.editor.as_ref().unwrap().snapshot(), before);
    assert_eq!(app.command_line.text(), "ls -l");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn with_the_editor_focused_no_key_reaches_the_list() {
    let edited = |dir: &Path| format!("rename {}", dir.join("a.txt").display());
    for (code, modifiers) in all_keys() {
        let (mut app, dir) = matrix_fixture("route_editor");
        let before = panes_snapshot(&app);
        handle_key(&mut app, code, modifiers).unwrap();
        // What the editor may open: its own prompt, the Rename of its
        // file, Save As, Go to line, its help page and its menu bar —
        // never a pane dialog, nothing run, the panes' menus or help.
        let what = opened(&app);
        let (dialog, rest) = what.split_once(';').unwrap();
        assert!(
            ["none", "unsaved", "text SaveAs", "text GotoLine"].contains(&dialog)
                || dialog == edited(&dir),
            "{code:?} {modifiers:?} opened {what}"
        );
        assert!(
            rest.contains("external false"),
            "{code:?} {modifiers:?}: {what}"
        );
        assert!(
            !rest.contains("the panes'"),
            "{code:?} {modifiers:?}: {what}"
        );
        assert!(
            rest.ends_with("help closed")
                || rest.ends_with(&format!("help {}", app::EDITOR_HELP_PAGE)),
            "{code:?} {modifiers:?}: {what}"
        );
        settle(&mut app);
        // Ctrl+U swaps the sides, the editor keeping the keys: swapped
        // back, they're as they were.
        if code == KeyCode::Char('u') && modifiers == KeyModifiers::CONTROL {
            assert_ne!(panes_snapshot(&app), before);
            assert!(app.editor_has_focus());
            app.swap_panels();
        }
        assert_eq!(panes_snapshot(&app), before, "{code:?} {modifiers:?}");
        assert!(app.quick_search.is_none() && !app.quick_view);
        std::fs::remove_dir_all(&dir).unwrap();
    }
    let (mut app, dir) = editing_beside_a_list("route_editor_paste");
    let before = panes_snapshot(&app);
    handle_paste(&mut app, "ls -l");
    assert_eq!(panes_snapshot(&app), before);
    assert_eq!(app.editor.as_ref().unwrap().lines()[0], "xls -ljeden");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_list_beside_the_editor_works_as_with_no_editor() {
    let (mut app, dir) = editing_beside_a_list("list_keys");
    to_the_list(&mut app);
    // Moving and marking, the command line, Esc clearing it — and never
    // closing the editor.
    press(&mut app, KeyCode::Down);
    assert_eq!(app.left.entries[app.left.selected].name, "b.txt");
    press(&mut app, KeyCode::Insert);
    assert!(app.left.marked.contains("b.txt"));
    typed(&mut app, "ls");
    assert_eq!(app.command_line.text(), "ls");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.command_line.text(), "");
    assert!(app.editor.is_some(), "the command line goes first");
    // Then Esc closes the editor, as from the editor: asking first.
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog_is_unsaved_changes());
    press(&mut app, KeyCode::Esc);
    assert!(app.editor.is_some());
    // The usual menu bar and its items, F2 renaming the list's entry.
    assert_eq!(app.menu_bar()[0].items, menu::MENU_BAR[0].items);
    assert!(app.action_enabled(Action::MkDir) && app.action_enabled(Action::Delete));
    // Copy and Move would go to the other pane, under the editor.
    for (key, verb) in [(5, "Copy"), (6, "Move")] {
        assert!(!app.action_enabled(if key == 5 { Action::Copy } else { Action::Move }));
        press(&mut app, KeyCode::F(key));
        assert!(matches!(app.dialog, Dialog::None));
        assert!(app.error_dialog.take().unwrap().starts_with(verb));
    }
    press(&mut app, KeyCode::F(2));
    match &app.dialog {
        Dialog::Rename { src, .. } => assert_eq!(src, &dir.join("b.txt")),
        _ => panic!("no Rename dialog"),
    }
    app.cancel_dialog();
    // Ctrl+S is the editor's Save only: on the list it does nothing.
    ctrl(&mut app, 's');
    assert!(matches!(app.dialog, Dialog::None));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn esc_on_the_list_closes_an_unchanged_editor_back_to_the_view_before() {
    let (mut app, dir) = app_on_a_file("list_esc_closes", "x\n", false);
    press(&mut app, KeyCode::F(3));
    press(&mut app, KeyCode::F(4));
    to_the_list(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(app.editor.is_none());
    assert!(app.quick_view, "back to the quick view F4 replaced");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn f3_beside_the_editor_closes_it_for_the_quick_view_asking_first() {
    let (mut app, dir) = editing_beside_a_list("list_f3");
    to_the_list(&mut app);
    press(&mut app, KeyCode::Down);
    // Unsaved changes: asked first; Cancel leaves everything as it was.
    press(&mut app, KeyCode::F(3));
    assert!(app.dialog_is_unsaved_changes());
    press(&mut app, KeyCode::Esc);
    assert!(app.editor.is_some() && !app.quick_view && app.list_focus);
    // Don't Save: the quick view of the file under the cursor.
    press(&mut app, KeyCode::F(3));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(app.editor.is_none());
    assert!(app.quick_view && !app.preview_focus);
    assert_eq!(app.left.preview_target(), Some(dir.join("b.txt")));
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"jeden\ndwa\n");
    // Unchanged, no question.
    press(&mut app, KeyCode::Esc);
    assert!(!app.quick_view, "Esc closes the quick view");
    press(&mut app, KeyCode::F(4));
    to_the_list(&mut app);
    press(&mut app, KeyCode::F(3));
    assert!(app.editor.is_none() && app.quick_view);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn f4_beside_the_editor_goes_back_to_it_or_opens_another_file() {
    let (mut app, dir) = editing_beside_a_list("list_f4");
    to_the_list(&mut app);
    press(&mut app, KeyCode::F(4));
    assert!(!app.list_focus, "on the edited file: back to it");
    assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));

    // Another file, with unsaved changes: asked first; Cancel keeps all.
    to_the_list(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(4));
    assert!(app.dialog_is_unsaved_changes());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
    assert!(app.editor.as_ref().unwrap().is_modified());
    // Don't Save: the other file, with the keyboard.
    press(&mut app, KeyCode::F(4));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    let editor = app.editor.as_ref().unwrap();
    assert_eq!(editor.path, dir.join("b.txt"));
    assert!(!editor.is_modified() && !app.list_focus);
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"jeden\ndwa\n");
    // Unchanged, the next one opens straight away; a directory doesn't.
    to_the_list(&mut app);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
    to_the_list(&mut app);
    app.left.select_name("sub");
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
    assert!(app.list_focus);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn quitting_from_the_list_still_asks_about_the_editors_changes() {
    for (code, modifiers) in [
        (KeyCode::F(10), KeyModifiers::NONE),
        (KeyCode::Char('q'), KeyModifiers::CONTROL),
    ] {
        let (mut app, dir) = editing_beside_a_list("list_quit");
        to_the_list(&mut app);
        handle_key(&mut app, code, modifiers).unwrap();
        assert!(matches!(
            app.dialog,
            Dialog::UnsavedChanges {
                quit_after: true,
                ..
            }
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn f10_and_ctrl_q_quit_while_an_archive_is_being_read() {
    for (code, modifiers) in [
        (KeyCode::F(10), KeyModifiers::NONE),
        (KeyCode::Char('q'), KeyModifiers::CONTROL),
    ] {
        let (mut app, dir) = app_on_a_file("archive_read_quit", "", false);
        archive::tests::zip_with(&dir.join("pack.zip"), &[("a.txt", b"a")]);
        app.left.reload().unwrap();
        app.left.select_name("pack.zip");
        // An index that never comes until it's given up on.
        app.set_indexer(Arc::new(|_: &Path, cancel: &AtomicBool| {
            while !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(fs_ops::Cancelled.into())
        }));
        press(&mut app, KeyCode::Enter);
        assert!(app.archive_load.is_some());
        // Other keys still do nothing while it reads.
        press(&mut app, KeyCode::F(5));
        assert!(app.archive_load.is_some() && matches!(app.dialog, Dialog::None));
        handle_key(&mut app, code, modifiers).unwrap();
        // Given up on, and on to Quit as from the panels.
        assert!(app.archive_load.is_none());
        assert!(matches!(app.dialog, Dialog::ConfirmQuit), "{code:?}");
        std::fs::remove_dir_all(&dir).unwrap();

        // With the editor's changes unsaved: asked about those first,
        // as from the panels.
        let (mut app, dir) = editing_beside_a_list("archive_read_quit_edited");
        archive::tests::zip_with(&dir.join("pack.zip"), &[("a.txt", b"a")]);
        to_the_list(&mut app);
        app.left.reload().unwrap();
        app.left.select_name("pack.zip");
        app.set_indexer(Arc::new(|_: &Path, cancel: &AtomicBool| {
            while !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(fs_ops::Cancelled.into())
        }));
        press(&mut app, KeyCode::Enter);
        assert!(app.archive_load.is_some());
        handle_key(&mut app, code, modifiers).unwrap();
        assert!(app.archive_load.is_none());
        assert!(
            matches!(
                app.dialog,
                Dialog::UnsavedChanges {
                    quit_after: true,
                    ..
                }
            ),
            "{code:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

fn save_as_field(app: &App) -> String {
    match &app.dialog {
        Dialog::TextInput {
            kind: app::TextInputKind::SaveAs,
            field,
            ..
        } => field.text().to_string(),
        _ => panic!("no Save As dialog"),
    }
}

#[test]
fn renamed_from_the_list_the_edited_file_is_saved_where_the_user_says() {
    let (mut app, dir) = editing_beside_a_list("list_rename_edited");
    to_the_list(&mut app);
    press(&mut app, KeyCode::F(2));
    for _ in 0.."a.txt".len() {
        press(&mut app, KeyCode::Backspace);
    }
    typed(&mut app, "c.txt");
    press(&mut app, KeyCode::Enter);
    // The editor stays on its file's old name, and says so.
    assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
    assert!(app.error_dialog.take().unwrap().contains("renamed to"));
    // Ctrl+S asks where, suggesting the new name.
    press(&mut app, KeyCode::Tab);
    ctrl(&mut app, 's');
    assert_eq!(save_as_field(&app), "c.txt");
    // Taken (it's the renamed file): asked again before replacing it.
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.dialog, Dialog::ConfirmSaveAs { .. }));
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    let editor = app.editor.as_ref().unwrap();
    assert_eq!(editor.path, dir.join("c.txt"));
    assert!(!editor.is_modified());
    assert_eq!(std::fs::read(dir.join("c.txt")).unwrap(), b"xjeden\ndwa\n");
    assert!(!dir.join("a.txt").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn deleted_from_the_list_the_edited_file_keeps_its_text_unsaved() {
    let (mut app, dir) = editing_beside_a_list("list_delete_edited");
    app.editor.as_mut().unwrap().mark_saved();
    app.use_trash = false;
    to_the_list(&mut app);
    press(&mut app, KeyCode::F(8));
    app.confirm_dialog().unwrap();
    assert!(!dir.join("a.txt").exists());
    assert!(
        app.error_dialog
            .take()
            .unwrap()
            .contains("renamed or deleted")
    );
    assert!(app.editor.as_ref().unwrap().is_modified());
    // The note isn't said again on every refresh.
    app.refresh_from_disk();
    assert!(app.error_dialog.is_none());
    // Save: where? The old name; saving there brings the file back.
    press(&mut app, KeyCode::Tab);
    ctrl(&mut app, 's');
    assert_eq!(save_as_field(&app), "a.txt");
    press(&mut app, KeyCode::Enter);
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"xjeden\ndwa\n");
    assert!(!app.editor.as_ref().unwrap().is_modified());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_changed_by_another_program_is_noticed_once() {
    let (mut app, dir) = editing_beside_a_list("outside_rename_edited");
    std::fs::rename(dir.join("a.txt"), dir.join("z.txt")).unwrap();
    // Missing once might be a program saving it anew: looked at again.
    app.refresh_from_disk();
    assert!(app.error_dialog.is_none());
    std::fs::rename(dir.join("z.txt"), dir.join("a.txt")).unwrap();
    app.refresh_from_disk();
    assert!(app.error_dialog.is_none(), "back: nothing to say");
    std::fs::rename(dir.join("a.txt"), dir.join("z.txt")).unwrap();
    app.refresh_from_disk();
    app.refresh_from_disk();
    let note = app.error_dialog.take().unwrap();
    assert!(note.contains("renamed or deleted"), "{note}");
    assert!(app.editor.as_ref().unwrap().is_modified());
    app.refresh_from_disk();
    assert!(app.error_dialog.is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_replaced_by_another_one_is_noticed_and_saved_through_save_as() {
    let (mut app, dir) = editing_beside_a_list("outside_replace_edited");
    // Another program writes a new file over it, the way many save.
    // On Windows a file is told by its creation time, which ticks only
    // every ~16 ms: one made right after the first could share it.
    if cfg!(windows) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::fs::write(dir.join("new.tmp"), "theirs, longer\n").unwrap();
    std::fs::rename(dir.join("new.tmp"), dir.join("a.txt")).unwrap();
    app.refresh_from_disk();
    let note = app.error_dialog.take().unwrap();
    assert!(note.contains("replaced on disk"), "{note}");
    // Then deleted too: the text has no copy anywhere — unsaved.
    app.editor.as_mut().unwrap().mark_saved();
    std::fs::remove_file(dir.join("a.txt")).unwrap();
    app.refresh_from_disk();
    app.refresh_from_disk();
    assert!(app.error_dialog.is_none(), "said once");
    assert!(app.editor.as_ref().unwrap().is_modified());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_mouse_gives_the_keyboard_to_what_it_clicks() {
    let (mut app, dir) = editing_beside_a_list("mouse_focus");
    app.left_pane_area = ratatui::layout::Rect::new(0, 1, 40, 20);
    app.editor_area = ratatui::layout::Rect::new(40, 1, 40, 20);
    app.editor_text_area = ratatui::layout::Rect::new(41, 2, 38, 15);
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(&mut app, down, 5, 5);
    assert!(app.list_focus);
    mouse(&mut app, down, 43, 2);
    assert!(!app.list_focus);
    assert_eq!(
        app.editor.as_ref().unwrap().cursor(),
        editor::Pos::new(0, 2)
    );
    // The wheel scrolls what's under it, the keyboard staying put.
    mouse(&mut app, down, 5, 5);
    let before = app.left.selected;
    mouse(&mut app, MouseEventKind::ScrollDown, 50, 5);
    assert!(app.list_focus);
    assert_eq!(app.left.selected, before);
    // (Past the wheel's debounce.)
    std::thread::sleep(std::time::Duration::from_millis(30));
    mouse(&mut app, MouseEventKind::ScrollDown, 5, 5);
    assert!(app.list_focus);
    assert_eq!(app.left.selected, before);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_mouse_under_the_lists_keyboard_leaves_the_editor_to_the_wheel() {
    let text: String = (0..60).map(|n| format!("line {n}\n")).collect();
    let (mut app, dir) = app_on_a_file("mouse_list_focus", &text, true);
    app.left_pane_area = ratatui::layout::Rect::new(0, 1, 40, 20);
    app.editor_area = ratatui::layout::Rect::new(40, 1, 40, 20);
    app.editor_text_area = ratatui::layout::Rect::new(41, 2, 38, 15);
    app.fn_key_tiles = vec![(
        ratatui::layout::Rect::new(48, 23, 7, 1),
        Some(Action::MkDir),
    )];
    app.editor.as_mut().unwrap().scroll_into_view(15, 38);
    to_the_list(&mut app);
    let cursor = app.editor.as_ref().unwrap().cursor();
    // A drag doesn't reach into the editor.
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 45, 5);
    assert_eq!(app.editor.as_ref().unwrap().cursor(), cursor);
    assert!(app.list_focus);
    // An F-key tile is the list's: F7 makes a directory there.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 50, 23);
    assert!(matches!(app.dialog, Dialog::TextInput { .. }));
    app.cancel_dialog();
    // The wheel over the editor scrolls it, the keyboard staying put.
    let before = app.editor.as_ref().unwrap().snapshot();
    mouse(&mut app, MouseEventKind::ScrollDown, 50, 5);
    assert_ne!(app.editor.as_ref().unwrap().snapshot(), before);
    assert_eq!(app.editor.as_ref().unwrap().cursor(), cursor);
    assert!(app.list_focus);
    // A click into the text ends a quick search on the list, like Tab.
    ctrl(&mut app, 'f');
    assert!(app.quick_search.is_some());
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 43, 3);
    assert!(!app.list_focus && app.quick_search.is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

fn edit(line: Option<usize>, file: Option<&str>) -> CliRequest {
    CliRequest::Edit {
        line,
        file: file.map(OsString::from),
    }
}

#[test]
fn edit_mode_is_asked_for_by_flag_or_by_the_name_pce() {
    assert_eq!(parse_args(args(&["--edit"])), edit(None, None));
    assert_eq!(
        parse_args(args(&["--edit", "a.txt"])),
        edit(None, Some("a.txt"))
    );
    assert_eq!(
        parse_args(args(&["a.txt", "--edit"])),
        edit(None, Some("a.txt"))
    );
    assert_eq!(
        parse_args(args(&["--edit", "+12", "a"])),
        edit(Some(12), Some("a"))
    );
    // A `+` without a number is a name; a line without a file is fine.
    assert_eq!(parse_args(args(&["--edit", "+x"])), edit(None, Some("+x")));
    assert_eq!(parse_args(args(&["--edit", "+3"])), edit(Some(3), None));
    assert!(matches!(
        parse_args(args(&["--edit", "a", "b"])),
        CliRequest::Invalid(_)
    ));
    assert_eq!(parse_args(args(&["--edit", "-h"])), CliRequest::Help);
    // Run as `pce` (a link, or the launcher's child named so).
    assert_eq!(
        parse_cli(args(&["/usr/bin/pce", "+2", "f"])),
        edit(Some(2), Some("f"))
    );
    assert_eq!(parse_cli(args(&["pce.exe"])), edit(None, None));
    assert_eq!(
        parse_cli(args(&["peter-commander", "d"])),
        run(Some("d"), None)
    );
}

#[test]
fn double_dash_ends_the_options_as_sudoedit_and_visudo_expect() {
    assert_eq!(
        parse_args(args(&["--edit", "--", "f"])),
        edit(None, Some("f"))
    );
    assert_eq!(
        parse_args(args(&["--edit", "+3", "--", "f"])),
        edit(Some(3), Some("f"))
    );
    // After `--`, a leading `-` (or `+`) is part of a name.
    assert_eq!(
        parse_args(args(&["--edit", "--", "-file"])),
        edit(None, Some("-file"))
    );
    assert_eq!(
        parse_args(args(&["--edit", "--", "+3"])),
        edit(None, Some("+3"))
    );
    assert_eq!(
        parse_args(args(&["--edit", "--", "-h"])),
        edit(None, Some("-h"))
    );
    assert_eq!(
        parse_cli(args(&["pce", "--", "/var/tmp/sudoers.XXXX"])),
        edit(None, Some("/var/tmp/sudoers.XXXX"))
    );
    assert_eq!(parse_args(args(&["--", "-dir"])), run(Some("-dir"), None));
}

#[cfg(unix)]
#[test]
fn a_name_that_isnt_utf8_is_a_name_not_a_crash() {
    use std::os::unix::ffi::OsStringExt;
    let latin2 = OsString::from_vec(b"zaba-\xbf.txt".to_vec());
    let parsed = parse_cli([OsString::from("pce"), latin2.clone()]);
    assert_eq!(
        parsed,
        CliRequest::Edit {
            line: None,
            file: Some(latin2.clone())
        }
    );
    let dir = std::env::temp_dir().join(format!("pc_test_pce_latin2_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let editor = editor_for(Some(&dir.join(&latin2)), None).unwrap();
    assert!(editor.new_file);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pce_refuses_what_it_cant_edit_before_any_ui() {
    let dir = std::env::temp_dir().join(format!("pc_test_pce_refuse_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("bin.dat"), b"\x00\x01").unwrap();
    std::fs::write(dir.join("latin2.txt"), b"\xb1").unwrap();
    let refused = |name: &str| editor_for(Some(&dir.join(name)), None);
    let why = |name: &str| refused(name).err().unwrap();
    assert!(why("bin.dat").contains("binary"));
    assert!(why("latin2.txt").contains("UTF-8"));
    assert!(refused("missing/new.txt").is_err(), "no such directory");
    // A new name in a directory that's there: an editor, nothing made.
    let editor = refused("new.txt").unwrap();
    assert!(editor.new_file && !dir.join("new.txt").exists());
    // +N: that line, or the last.
    std::fs::write(dir.join("lines.txt"), "a\nb\nc\n").unwrap();
    let path = dir.join("lines.txt");
    assert_eq!(
        editor_for(Some(&path), Some(2)).unwrap().cursor(),
        editor::Pos::new(1, 0)
    );
    assert_eq!(
        editor_for(Some(&path), Some(99)).unwrap().cursor(),
        editor::Pos::new(2, 0)
    );
    assert!(editor_for(None, None).unwrap().untitled);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `pce` on `dir/name` (made with `text` unless `None`).
fn pce_on(dir_name: &str, name: &str, text: Option<&str>) -> (App, PathBuf) {
    let dir = fs_ops::test_dir(&format!("pc_test_pce_{dir_name}"));
    if let Some(text) = text {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let editor = editor_for(Some(&dir.join(name)), None).unwrap();
    let mut app = App::editor_only(editor).unwrap();
    app.clipboard = clipboard::Clipboard::internal();
    (app, dir)
}

/// Ctrl+U swaps the sides from the list, whatever's typed on the command
/// line (which stays), the editor beside it going along; with the
/// editor's keyboard as well, the editor keeping it and all it holds; not
/// with the editor full screen, and `pce` has no sides to swap.
#[test]
fn ctrl_u_swaps_the_panels_from_the_list_and_the_editor_but_not_in_pce() {
    let (mut app, dir) = app_on_a_file("ctrl_u", "x\n", false);
    let right_dir = app.right.real_dir().to_path_buf();
    typed(&mut app, "ls");
    ctrl(&mut app, 'u');
    assert_eq!(app.active, app::Side::Right);
    assert_eq!(app.right.real_dir(), dir.as_path());
    assert_eq!(app.left.real_dir(), right_dir.as_path());
    assert_eq!(app.command_line.text(), "ls");
    app.command_line.clear();
    // The editor in its pane, with the keyboard: swapped, the editor
    // keeping the keys, its text, cursor, selection, undo and dirty flag.
    app.run_action(Action::Edit).unwrap();
    assert!(app.editor_has_focus());
    typed(&mut app, "y");
    handle_key(&mut app, KeyCode::Left, KeyModifiers::SHIFT).unwrap();
    let cursor = app.editor.as_ref().unwrap().cursor();
    let selection = app.editor.as_ref().unwrap().selection();
    assert!(selection.is_some());
    ctrl(&mut app, 'u');
    assert_eq!(app.active, app::Side::Left);
    assert_eq!(app.left.real_dir(), dir.as_path());
    assert!(app.editor_has_focus());
    let editor = app.editor.as_ref().unwrap();
    assert_eq!(editor.to_bytes(), b"yx\n");
    assert_eq!(editor.cursor(), cursor);
    assert_eq!(editor.selection(), selection);
    assert!(editor.is_modified());
    ctrl(&mut app, 'z');
    assert_eq!(app.editor.as_ref().unwrap().to_bytes(), b"x\n");
    // From the list beside it, swapped back, the editor along.
    to_the_list(&mut app);
    ctrl(&mut app, 'u');
    assert_eq!(app.active, app::Side::Right);
    assert_eq!(app.right.real_dir(), dir.as_path());
    assert!(app.editor.is_some() && app.list_focus);
    // Full screen: nothing to swap.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::F(4));
    assert!(app.editor.as_ref().unwrap().full_screen);
    ctrl(&mut app, 'u');
    assert_eq!(app.active, app::Side::Right);
    assert_eq!(app.right.real_dir(), dir.as_path());
    std::fs::remove_dir_all(&dir).unwrap();

    let (mut pce, dir) = pce_on("ctrl_u", "a.txt", Some("x\n"));
    let before = pce.split;
    ctrl(&mut pce, 'u');
    assert_eq!(pce.split, before);
    assert_eq!(pce.active, app::Side::Left);
    assert_eq!(pce.editor.as_ref().unwrap().to_bytes(), b"x\n");
    assert!(!pce.action_enabled(Action::SwapPanels));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pce_edits_a_commit_message_and_ends_when_closed() {
    let (mut app, dir) = pce_on("commit", "COMMIT_EDITMSG", Some("\n# Please enter...\n"));
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(dir.join("COMMIT_EDITMSG")).unwrap().ino()
    };
    let editor = app.editor.as_ref().unwrap();
    assert!(editor.full_screen && app.editor_only);
    let titles: Vec<&str> = app.menu_bar().iter().map(|c| c.title).collect();
    assert_eq!(titles, ["File", "Edit", "Options", "Command"]);
    let items: Vec<Action> = app
        .menu_bar()
        .iter()
        .flat_map(|c| c.items.iter().copied())
        .collect();
    assert!(!items.contains(&Action::ShowLogs) && items.contains(&Action::SaveAs));
    // Options: only what the editor on its own can use, no panes' or quick
    // view's items.
    app.split = 300;
    let options = app
        .menu_bar()
        .iter()
        .find(|c| c.title == "Options")
        .unwrap();
    assert_eq!(
        options.items,
        [Action::Settings, Action::Separator, Action::WrapLines]
    );
    assert!(app.action_enabled(Action::Settings) && app.action_enabled(Action::WrapLines));
    assert!(!app.action_enabled(Action::HexView) && !app.action_enabled(Action::EqualPanes));
    typed(&mut app, "Fix the thing");
    ctrl(&mut app, 's');
    press(&mut app, KeyCode::Esc);
    assert!(app.should_quit, "closed: the program ends");
    assert_eq!(
        std::fs::read_to_string(dir.join("COMMIT_EDITMSG")).unwrap(),
        "Fix the thing\n# Please enter...\n"
    );
    // Written in place: the same file, as crontab -e requires.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::metadata(dir.join("COMMIT_EDITMSG")).unwrap().ino(),
            inode
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pce_has_no_panes_to_switch_to_and_quits_without_asking_twice() {
    let (mut app, dir) = pce_on("keys", "a.txt", Some("x\n"));
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.editor.as_ref().unwrap().lines()[0], "    x");
    assert!(!app.list_focus);
    press(&mut app, KeyCode::F(4));
    assert!(
        app.editor.as_ref().unwrap().full_screen,
        "F4: no pane to go to"
    );
    press(&mut app, KeyCode::F(1));
    assert_eq!(app.help_page, app::EDITOR_HELP_PAGE);
    press(&mut app, KeyCode::Esc);
    // Changed: F10 asks; Don't Save ends it, the file as it was.
    press(&mut app, KeyCode::F(10));
    assert!(app.dialog_is_unsaved_changes());
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(app.should_quit);
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"x\n");
    // Unchanged: Ctrl+Q just quits, no "Really quit?".
    let (mut app, dir2) = pce_on("keys_clean", "a.txt", Some("x\n"));
    ctrl(&mut app, 'q');
    assert!(app.should_quit && matches!(app.dialog, Dialog::None));
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&dir2).unwrap();
}

#[test]
fn pce_on_a_new_name_makes_the_file_only_when_saved() {
    let (mut app, dir) = pce_on("new", "new.txt", None);
    press(&mut app, KeyCode::Esc);
    assert!(app.should_quit && matches!(app.dialog, Dialog::None));
    assert!(!dir.join("new.txt").exists());
    let (mut app, _) = pce_on("new", "new.txt", None);
    typed(&mut app, "hi");
    ctrl(&mut app, 's');
    assert_eq!(std::fs::read(dir.join("new.txt")).unwrap(), b"hi\n");
    assert!(!app.editor.as_ref().unwrap().new_file);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pce_leaves_the_panes_saved_state_alone() {
    let config = std::env::temp_dir().join(format!("pc_test_pce_cfg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&config);
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("last_dirs"), "/left\n/right\n").unwrap();
    state::test_dir::set(Some(config.clone()));
    let (app, dir) = pce_on("state", "a.txt", Some("x"));
    let cwd = env::current_dir().unwrap();
    assert_eq!(
        (app.left.shown_path(), app.right.shown_path()),
        (cwd.clone(), cwd.clone())
    );
    app.save_state();
    assert_eq!(
        std::fs::read_to_string(config.join("last_dirs")).unwrap(),
        "/left\n/right\n"
    );
    assert!(!config.join("sort").exists());
    state::test_dir::set(None);
    std::fs::remove_dir_all(&config).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pce_on_a_directory_starts_the_file_manager_there() {
    let dir = std::env::temp_dir().join(format!("pc_test_pce_dir_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let start = |arg: &Path, line| start_for_edit(Some(arg), line);
    let left_pane = |start| match start {
        Ok(Start::Panes(dirs)) => dirs.left.expect("the left pane's directory"),
        Ok(Start::Editor(_)) => panic!("the editor, not the panes"),
        Err(message) => panic!("{message}"),
    };
    let real = dir.canonicalize().unwrap();
    assert_eq!(left_pane(start(&dir, None)), real);
    // `+N` means nothing for a directory.
    assert_eq!(
        left_pane(start(&dir.join("sub"), Some(3))),
        real.join("sub")
    );
    // A link to a directory is one.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("sub"), dir.join("link")).unwrap();
        assert_eq!(left_pane(start(&dir.join("link"), None)), real.join("sub"));
    }
    // `.`: where it's run.
    assert_eq!(
        left_pane(start_for_edit(Some(Path::new(".")), None)),
        env::current_dir().unwrap().canonicalize().unwrap()
    );
    // A file, or a name not there yet, is still the editor.
    assert!(matches!(
        start(&dir.join("a.txt"), None),
        Ok(Start::Editor(_))
    ));
    match start(&dir.join("new.txt"), None) {
        Ok(Start::Editor(editor)) => assert!(editor.new_file),
        _ => panic!("a new file in the editor"),
    }
    assert!(matches!(start_for_edit(None, None), Ok(Start::Editor(_))));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pce_asks_before_saving_over_a_new_file_someone_else_made() {
    let (mut app, dir) = pce_on("new_taken", "new.txt", None);
    typed(&mut app, "mine");
    std::fs::write(dir.join("new.txt"), "theirs").unwrap();
    ctrl(&mut app, 's');
    assert!(matches!(app.dialog, Dialog::ConfirmSaveAs { .. }));
    press(&mut app, KeyCode::Esc);
    assert_eq!(std::fs::read(dir.join("new.txt")).unwrap(), b"theirs");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pce_on_a_new_name_isnt_taken_for_a_vanished_file() {
    let (mut app, dir) = pce_on("new_quiet", "new.txt", None);
    app.refresh_from_disk();
    app.refresh_from_disk();
    assert!(app.error_dialog.is_none());
    assert!(!app.editor.as_ref().unwrap().is_modified());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn pce_on_a_dangling_link_makes_its_target_and_keeps_the_link() {
    let dir = std::env::temp_dir().join(format!("pc_test_pce_link_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink("target.txt", dir.join("link.txt")).unwrap();
    let editor = editor_for(Some(&dir.join("link.txt")), None).unwrap();
    assert!(editor.new_file);
    let mut app = App::editor_only(editor).unwrap();
    typed(&mut app, "via link");
    ctrl(&mut app, 's');
    assert!(
        matches!(app.dialog, Dialog::None),
        "no Replace for its own file"
    );
    assert_eq!(
        std::fs::read(dir.join("target.txt")).unwrap(),
        b"via link\n"
    );
    assert!(
        std::fs::symlink_metadata(dir.join("link.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pce_refuses_big_unreadable_and_slashed_names() {
    let dir = std::env::temp_dir().join(format!("pc_test_pce_refuse2_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let big = std::fs::File::create(dir.join("big.txt")).unwrap();
    big.set_len(editor::MAX_FILE_BYTES + 1).unwrap();
    let why = |path: &Path| editor_for(Some(path), None).err().unwrap();
    assert!(why(&dir.join("big.txt")).contains("10 MB"));
    assert!(why(Path::new(&format!("{}/new.txt/", dir.display()))).contains("cannot edit"));
    #[cfg(unix)]
    if unsafe { libc::geteuid() } != 0 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(dir.join("secret.txt"), "x").unwrap();
        std::fs::set_permissions(
            dir.join("secret.txt"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
        assert!(why(&dir.join("secret.txt")).contains("ermission"));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn pce_ends_in_failure_after_a_save_that_failed_part_way() {
    // /dev/full takes the open but no byte: a save that got going.
    let editor = Editor::from_bytes(PathBuf::from("/dev/full"), b"x")
        .ok()
        .unwrap();
    let mut app = App::editor_only(editor).unwrap();
    typed(&mut app, "y");
    ctrl(&mut app, 's');
    let error = app.error_dialog.take().unwrap();
    assert!(error.contains("may be damaged"), "{error}");
    assert_eq!(app.damaged_file.as_deref(), Some(Path::new("/dev/full")));
    // Quitting without a save that works: still failed, for main to say.
    ctrl(&mut app, 'q');
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(app.should_quit);
    assert!(app.damaged_file.is_some());
}

fn draw_screen(app: &mut App) -> ratatui::Terminal<ratatui::backend::TestBackend> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    terminal
}

/// Where the last drawn dialog put `hit`, and what's written there.
fn dialog_tile(
    app: &App,
    terminal: &ratatui::Terminal<ratatui::backend::TestBackend>,
    hit: DialogHit,
) -> (ratatui::layout::Rect, String) {
    let (rect, _) = *app
        .dialog_tiles
        .iter()
        .find(|(_, h)| *h == hit)
        .unwrap_or_else(|| panic!("no {hit:?} among {:?}", app.dialog_tiles));
    let buf = terminal.backend().buffer();
    let text = (rect.x..rect.right())
        .map(|x| buf[(x, rect.y)].symbol().to_string())
        .collect();
    (rect, text)
}

/// Draws, then clicks the middle of `hit`.
fn click_hit(app: &mut App, hit: DialogHit) -> String {
    let terminal = draw_screen(app);
    let (rect, text) = dialog_tile(app, &terminal, hit);
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(app, down, rect.x + rect.width / 2, rect.y);
    text
}

#[test]
fn quit_dialog_buttons_take_clicks_and_the_rest_of_the_screen_does_not() {
    for classic in [true, false] {
        let (mut app, dir) = app_on_a_file("click_quit", "x\n", false);
        app.classic_style = classic;
        app.run_action(Action::Quit).unwrap();
        assert!(matches!(app.dialog, Dialog::ConfirmQuit));
        let terminal = draw_screen(&mut app);
        let (quit, text) = dialog_tile(&app, &terminal, DialogHit::Button(0));
        assert_eq!(text, "[ Quit ]");
        assert_eq!(
            dialog_tile(&app, &terminal, DialogHit::Button(1)).1,
            "[ Cancel ]"
        );
        // Beside a button, on the panes, on the F-key bar: nothing.
        let down = MouseEventKind::Down(MouseButton::Left);
        for (column, row) in [(quit.x - 1, quit.y), (2, 2), (76, 23), (2, 0)] {
            mouse(&mut app, down, column, row);
            assert!(matches!(app.dialog, Dialog::ConfirmQuit));
            assert!(!app.menu_open && !app.should_quit);
        }
        assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Cancel ]");
        assert!(matches!(app.dialog, Dialog::None) && !app.should_quit);

        app.run_action(Action::Quit).unwrap();
        click_hit(&mut app, DialogHit::Button(0));
        assert!(app.should_quit);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn a_click_on_a_field_gives_it_the_keyboard_and_ok_goes_ahead() {
    let (mut app, dir) = app_on_a_file("click_mkdir", "x\n", false);
    app.run_action(Action::MkDir).unwrap();
    press(&mut app, KeyCode::Down);
    let editing = |app: &App| matches!(app.dialog, Dialog::TextInput { editing: true, .. });
    assert!(!editing(&app));
    click_hit(&mut app, DialogHit::Field);
    assert!(editing(&app));
    for c in "nowy".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(mkdir_field(&app), "nowy");
    // OK from the field: the button is chosen, then pressed.
    assert_eq!(click_hit(&mut app, DialogHit::Button(0)), "[ OK ]");
    assert!(matches!(app.dialog, Dialog::None));
    assert!(dir.join("nowy").is_dir());

    app.run_action(Action::MkDir).unwrap();
    press(&mut app, KeyCode::Char('z'));
    click_hit(&mut app, DialogHit::Button(1));
    assert!(matches!(app.dialog, Dialog::None));
    assert!(!dir.join("z").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pack_formats_take_clicks() {
    let (mut app, dir) = app_on_a_file("click_pack", "text", false);
    app.open_menu_at(0);
    let items = app.menu_bar()[0].items;
    app.menu_item = items.iter().position(|&a| a == Action::Pack).unwrap();
    press(&mut app, KeyCode::Enter);
    let pack = |app: &App| match &app.dialog {
        Dialog::Pack(pack) => (pack.field.text().to_string(), pack.editing, pack.on_format),
        _ => panic!("no Pack dialog"),
    };
    assert_eq!(click_hit(&mut app, DialogHit::Choice(1)), "( ) tar.gz");
    assert_eq!(pack(&app), ("a.txt.tar.gz".to_string(), false, true));
    assert_eq!(click_hit(&mut app, DialogHit::Choice(0)), "( ) zip");
    assert_eq!(pack(&app), ("a.txt.zip".to_string(), false, true));
    click_hit(&mut app, DialogHit::Field);
    assert_eq!(pack(&app), ("a.txt.zip".to_string(), true, false));
    assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Cancel ]");
    assert!(matches!(app.dialog, Dialog::None));
    assert!(!dir.join("a.txt.zip").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_info_preset_takes_clicks_on_its_halves() {
    let (mut app, dir) = app_on_a_file("click_preset", "x\n", false);
    app.git_available = true;
    let before = (app.column_headers, app.line_numbers, app.readable_diffs);
    app.run_action(Action::Settings).unwrap();
    // Off the top row first, so the click has to select it.
    app.settings_move_down();
    let right = click_hit(&mut app, DialogHit::Setting { row: 0, side: 1 });
    assert!(right.contains("Minimum info"), "{right:?}");
    assert!(matches!(app.dialog, Dialog::Settings { selected: 0, .. }));
    assert_eq!(app.info_preset(), Some(false));
    assert!(!app.column_headers && !app.line_numbers && app.readable_diffs);
    let left = click_hit(&mut app, DialogHit::Setting { row: 0, side: 0 });
    assert!(left.contains("Full info"), "{left:?}");
    assert_eq!(app.info_preset(), Some(true));
    assert!(app.column_headers && app.line_numbers && !app.readable_diffs);
    assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Cancel ]");
    assert_eq!(
        (app.column_headers, app.line_numbers, app.readable_diffs),
        before
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn settings_switches_take_clicks_and_cancel_puts_them_back() {
    let (mut app, dir) = app_on_a_file("click_settings", "x\n", false);
    let row = app::SettingItem::ALL
        .iter()
        .position(|&item| item == app::SettingItem::MouseCapture)
        .unwrap();
    let before = app.mouse_capture;
    app.run_action(Action::Settings).unwrap();
    let right = click_hit(&mut app, DialogHit::Setting { row, side: 1 });
    assert!(right.contains("Terminal mouse"), "{right:?}");
    assert!(!app.mouse_capture);
    assert!(matches!(app.dialog, Dialog::Settings { selected, .. } if selected == row));
    let left = click_hit(&mut app, DialogHit::Setting { row, side: 0 });
    assert!(left.contains("App mouse clicks"), "{left:?}");
    assert!(app.mouse_capture);
    click_hit(&mut app, DialogHit::Setting { row, side: 1 });
    assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Cancel ]");
    assert!(matches!(app.dialog, Dialog::None));
    assert_eq!(app.mouse_capture, before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The Settings buttons take the focus: Down past the last switch or Tab
/// to Save, Tab/Right on to Cancel, round to the first switch; Shift+Tab
/// and Left back; Up from the buttons to the last switch.
#[test]
fn the_settings_buttons_take_the_focus_from_the_keys() {
    let (mut app, dir) = app_on_a_file("settings_button_keys", "x\n", false);
    let last = app::SettingItem::ALL.len() - 1;
    let at = |app: &App| match app.dialog {
        Dialog::Settings {
            selected, button, ..
        } => (selected, button),
        _ => panic!("Settings closed"),
    };
    app.run_action(Action::Settings).unwrap();
    for _ in 0..last {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(at(&app), (last, None));
    press(&mut app, KeyCode::Down);
    assert_eq!(at(&app), (last, Some(0)));
    press(&mut app, KeyCode::Right);
    assert_eq!(at(&app), (last, Some(1)));
    press(&mut app, KeyCode::Left);
    assert_eq!(at(&app), (last, Some(0)));
    press(&mut app, KeyCode::Up);
    assert_eq!(at(&app), (last, None));
    // Tab from a switch in the middle, round and back.
    if let Dialog::Settings { selected, .. } = &mut app.dialog {
        *selected = 3;
    }
    press(&mut app, KeyCode::Tab);
    assert_eq!(at(&app), (3, Some(0)));
    press(&mut app, KeyCode::Tab);
    assert_eq!(at(&app), (3, Some(1)));
    press(&mut app, KeyCode::Tab);
    assert_eq!(at(&app), (0, None));
    press(&mut app, KeyCode::BackTab);
    assert_eq!(at(&app), (0, Some(1)));
    press(&mut app, KeyCode::BackTab);
    assert_eq!(at(&app), (0, Some(0)));
    press(&mut app, KeyCode::BackTab);
    assert_eq!(at(&app), (0, None));
    // Space on a button switches nothing.
    let before: Vec<bool> = app::SettingItem::ALL
        .iter()
        .map(|item| app.setting_value(*item))
        .collect();
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(at(&app), (0, Some(0)));
    let after: Vec<bool> = app::SettingItem::ALL
        .iter()
        .map(|item| app.setting_value(*item))
        .collect();
    assert_eq!(after, before);
    // A click on a switch takes the focus back from the buttons.
    let row = app::SettingItem::ALL
        .iter()
        .position(|&item| item == app::SettingItem::MouseCapture)
        .unwrap();
    click_hit(&mut app, DialogHit::Setting { row, side: 0 });
    assert_eq!(at(&app), (row, None));
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.dialog, Dialog::None));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Enter on Cancel puts the switches back; on Save, or on a switch, keeps
/// them.
#[test]
fn enter_on_the_settings_cancel_button_saves_nothing() {
    let (mut app, dir) = app_on_a_file("settings_enter_cancel", "x\n", false);
    let row = app::SettingItem::ALL
        .iter()
        .position(|&item| item == app::SettingItem::ClassicStyle)
        .unwrap();
    let before = app.classic_style;
    // Opens Settings and flips the switch there, giving what it was.
    let open_and_flip = |app: &mut App| {
        app.run_action(Action::Settings).unwrap();
        if let Dialog::Settings { selected, .. } = &mut app.dialog {
            *selected = row;
        }
        let was = app.classic_style;
        press(app, KeyCode::Char(' '));
        assert_ne!(app.classic_style, was);
        was
    };
    let was = open_and_flip(&mut app);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.dialog, Dialog::None));
    assert_eq!(app.classic_style, was);
    let was = open_and_flip(&mut app);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.dialog, Dialog::None));
    assert_ne!(app.classic_style, was);
    // Back, Enter straight from the switch.
    let was = open_and_flip(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.dialog, Dialog::None));
    assert_ne!(app.classic_style, was);
    assert_eq!(app.classic_style, before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The titled dividers between the groups take no clicks, nor the
/// arrows: each is passed over to the switch under it.
#[test]
fn the_settings_dividers_take_no_clicks_and_are_passed_over() {
    let (mut app, dir) = app_on_a_file("click_settings_rules", "x\n", false);
    let all = app::SettingItem::ALL;
    let before: Vec<bool> = all.iter().map(|item| app.setting_value(*item)).collect();
    app.run_action(Action::Settings).unwrap();
    for (row, item) in all.iter().enumerate() {
        let Some(title) = item.group_title() else {
            continue;
        };
        let terminal = draw_screen(&mut app);
        let (rect, _) = dialog_tile(&app, &terminal, DialogHit::Setting { row, side: 0 });
        let buf = terminal.backend().buffer();
        let rule: String = (0..buf.area.width)
            .map(|x| buf[(x, rect.y - 1)].symbol().to_string())
            .collect();
        assert!(rule.contains(title), "{rule:?}");
        assert!(
            !app.dialog_tiles.iter().any(|(r, _)| r.y == rect.y - 1),
            "{title}"
        );
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, down, rect.x + 2, rect.y - 1);
        assert!(matches!(app.dialog, Dialog::Settings { selected: 0, .. }));
        // Down from the switch over it lands right under it.
        if let Dialog::Settings { selected, .. } = &mut app.dialog {
            *selected = row - 1;
        }
        press(&mut app, KeyCode::Down);
        assert!(matches!(app.dialog, Dialog::Settings { selected, .. } if selected == row));
        press(&mut app, KeyCode::Up);
        assert!(matches!(app.dialog, Dialog::Settings { selected, .. } if selected == row - 1));
        if let Dialog::Settings { selected, .. } = &mut app.dialog {
            *selected = 0;
        }
    }
    let after: Vec<bool> = all.iter().map(|item| app.setting_value(*item)).collect();
    assert_eq!(after, before, "nothing switched");
    press(&mut app, KeyCode::Esc);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unsaved_changes_buttons_take_clicks() {
    let (mut app, dir) = editing_beside_a_list("click_unsaved");
    press(&mut app, KeyCode::F(10));
    assert!(app.dialog_is_unsaved_changes());
    assert_eq!(click_hit(&mut app, DialogHit::Button(2)), "[ Cancel ]");
    assert!(matches!(app.dialog, Dialog::None));
    assert!(app.editor.is_some() && !app.should_quit);
    press(&mut app, KeyCode::F(10));
    assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Don't Save ]");
    assert!(app.should_quit);
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "jeden\ndwa\n"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An error over a dialog takes the clicks; its OK leaves the dialog.
#[test]
fn the_error_box_on_top_takes_the_clicks() {
    let (mut app, dir) = app_on_a_file("click_error", "x\n", false);
    app.run_action(Action::Quit).unwrap();
    app.set_error("Coś nie tak".to_string());
    let terminal = draw_screen(&mut app);
    assert_eq!(app.dialog_tiles.len(), 1);
    assert_eq!(
        dialog_tile(&app, &terminal, DialogHit::Button(0)).1,
        "[ OK ]"
    );
    click_hit(&mut app, DialogHit::Button(0));
    assert!(app.error_dialog.is_none());
    assert!(matches!(app.dialog, Dialog::ConfirmQuit) && !app.should_quit);
    // Closed, nothing is left to click.
    app.dialog = Dialog::None;
    draw_screen(&mut app);
    assert!(app.dialog_tiles.is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A listing with a directory and more files than the pane shows.
fn app_on_a_long_list(name: &str) -> (App, PathBuf) {
    let (mut app, dir) = app_on_a_file(name, "x\n", false);
    std::fs::create_dir(dir.join("sub")).unwrap();
    for n in 0..30 {
        std::fs::write(dir.join(format!("f{n:02}.txt")), "").unwrap();
    }
    app.left.reload().unwrap();
    app.right = pane::Pane::new(dir.clone(), false).unwrap();
    (app, dir)
}

/// Where the last drawn frame put entry `idx` of `side`'s listing (as
/// `selected` counts), and the text of its row there.
fn pane_row(
    app: &App,
    terminal: &ratatui::Terminal<ratatui::backend::TestBackend>,
    side: app::Side,
    idx: usize,
) -> (u16, u16, String) {
    let hits = app.pane_hits(side);
    let n = hits
        .targets
        .iter()
        .position(|&target| target == Some(idx))
        .unwrap_or_else(|| panic!("row {idx} not shown in {:?}", hits.targets));
    let y = hits.rows.y + n as u16;
    let buf = terminal.backend().buffer();
    let text = (hits.rows.x..hits.rows.right())
        .map(|x| buf[(x, y)].symbol().to_string())
        .collect();
    (hits.rows.x + 1, y, text)
}

/// Draws, then clicks entry `idx` of `side`'s listing with `button`;
/// says what the row read.
fn click_row(app: &mut App, side: app::Side, idx: usize, button: MouseButton) -> String {
    let terminal = draw_screen(app);
    let (column, row, text) = pane_row(app, &terminal, side, idx);
    mouse(app, MouseEventKind::Down(button), column, row);
    text
}

fn entry_index(pane: &pane::Pane, name: &str) -> usize {
    pane.entries.iter().position(|e| e.name == name).unwrap()
}

#[test]
fn a_click_puts_the_cursor_on_a_row_and_a_double_click_opens_it() {
    let (mut app, dir) = app_on_a_long_list("click_rows");
    let left = app::Side::Left;
    // Scrolled down: the click goes by what's on the screen.
    press(&mut app, KeyCode::End);
    draw_screen(&mut app);
    assert!(app.left_list_state.offset() > 0);
    let f20 = entry_index(&app.left, "f20.txt");
    assert!(click_row(&mut app, left, f20, MouseButton::Left).contains("f20.txt"));
    assert_eq!(app.left.selected, f20);

    // What's typed on the command line stays there, not run.
    let sub = entry_index(&app.left, "sub");
    press(&mut app, KeyCode::Home);
    app.command_line = crate::transfer::TextField::new("echo".to_string());
    assert!(click_row(&mut app, left, sub, MouseButton::Left).contains("sub"));
    assert_eq!(app.left.real_dir(), dir.as_path());
    // Too late for a double click: just a click again.
    let (at, _, _) = app.last_click.as_mut().unwrap();
    *at -= DOUBLE_CLICK + Duration::from_millis(1);
    click_row(&mut app, left, sub, MouseButton::Left);
    assert_eq!(app.left.real_dir(), dir.as_path());
    click_row(&mut app, left, sub, MouseButton::Left);
    assert_eq!(app.left.real_dir(), dir.join("sub").as_path());
    assert_eq!(app.command_line.text(), "echo");
    // A third click is a first one again.
    std::fs::write(dir.join("sub/b.txt"), "").unwrap();
    app.left.reload().unwrap();
    assert!(click_row(&mut app, left, 1, MouseButton::Left).contains("b.txt"));
    assert_eq!(app.left.real_dir(), dir.join("sub").as_path());
    assert_eq!(app.left.selected_entry().unwrap().name, "b.txt");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A double click on a text file edits it, as F4 does; on anything
/// else it does what Enter does.
#[test]
fn a_double_click_edits_a_text_file_and_opens_the_rest_as_enter() {
    let (mut app, dir) = app_on_a_file("double_click_edit", "kot\n", false);
    std::fs::write(dir.join("b.bin"), b"\0\x01").unwrap();
    std::fs::create_dir(dir.join("sub")).unwrap();
    app.left.reload().unwrap();
    let left = app::Side::Left;
    let double = |app: &mut App, name: &str| {
        let idx = entry_index(&app.left, name);
        click_row(app, left, idx, MouseButton::Left);
        assert!(click_row(app, left, idx, MouseButton::Left).contains(name));
    };
    // Binary: as Enter, nothing (and no complaint).
    double(&mut app, "b.bin");
    assert!(app.editor.is_none() && app.error_dialog.is_none());
    double(&mut app, "a.txt");
    let editor = app.editor.as_ref().expect("a.txt in the editor");
    assert_eq!(editor.file_name(), "a.txt");
    app.run_action(Action::Close).unwrap();
    assert!(app.editor.is_none());
    // A directory: in, as ever.
    double(&mut app, "sub");
    assert_eq!(app.left.real_dir(), dir.join("sub").as_path());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Enter on a text file edits it too, as F4 does — unless something is
/// typed on the command line, which Enter runs instead; on a binary
/// file it still does nothing.
#[test]
fn enter_edits_a_text_file_unless_the_command_line_has_something() {
    let (mut app, dir) = app_on_a_file("enter_edit", "kot\n", false);
    std::fs::write(dir.join("b.bin"), b"\0\x01").unwrap();
    app.left.reload().unwrap();
    app.left.select_name("b.bin");
    press(&mut app, KeyCode::Enter);
    assert!(app.editor.is_none() && app.error_dialog.is_none());
    assert!(app.external_request.is_none());

    app.left.select_name("a.txt");
    app.command_line = crate::transfer::TextField::new("true".to_string());
    press(&mut app, KeyCode::Enter);
    assert!(app.editor.is_none(), "the command line runs instead");
    assert!(app.command_line.is_empty());
    app.external_request = None;

    press(&mut app, KeyCode::Enter);
    let editor = app.editor.as_ref().expect("a.txt in the editor");
    assert_eq!(editor.file_name(), "a.txt");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A program: Enter runs it, as ever (NC); a double click edits a text
/// one (a script, or any file where everything is executable) and runs
/// a binary one.
#[cfg(unix)]
#[test]
fn enter_runs_a_program_and_a_double_click_edits_a_script() {
    use std::os::unix::fs::PermissionsExt;
    let (mut app, dir) = app_on_a_file("enter_program", "kot\n", false);
    let executable = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    executable("build.sh", b"#!/bin/sh\necho hi\n");
    executable("prog", b"\x7fELF\0\x01\x02");
    app.left.reload().unwrap();
    let left = app::Side::Left;
    let run = |app: &mut App| match app.external_request.take() {
        Some(ExternalRequest::Shell { command, .. }) => command,
        _ => panic!("expected a run"),
    };

    app.left.select_name("build.sh");
    press(&mut app, KeyCode::Enter);
    assert!(app.editor.is_none());
    assert_eq!(run(&mut app), "./build.sh");

    let double = |app: &mut App, name: &str| {
        let idx = entry_index(&app.left, name);
        click_row(app, left, idx, MouseButton::Left);
        assert!(click_row(app, left, idx, MouseButton::Left).contains(name));
    };
    double(&mut app, "prog");
    assert!(app.editor.is_none());
    assert_eq!(run(&mut app), "./prog");

    double(&mut app, "build.sh");
    assert!(app.external_request.is_none());
    let editor = app.editor.as_ref().expect("build.sh in the editor");
    assert_eq!(editor.file_name(), "build.sh");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A click on the path in a pane's top border copies it; in the Changes
/// view, the repository's root.
#[test]
fn a_click_on_a_panes_path_copies_it() {
    let (mut app, dir) = app_on_a_file("click_title", "x\n", false);
    app.active = app::Side::Right;
    draw_screen(&mut app);
    let title = app.pane_hits(app::Side::Left).title;
    assert!(title.width > 0);
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(&mut app, down, title.x + title.width - 1, title.y);
    assert_eq!(app.active, app::Side::Left, "and it has the keyboard");
    let path = dir.to_string_lossy().into_owned();
    assert_eq!(app.clipboard.paste(), path);
    // Said in passing, no popup to close.
    assert!(app.error_dialog.is_none());
    assert_eq!(app.flash.as_ref().unwrap().0, format!("Copied: {path}"));
    // Past the path, on the border: nothing copied.
    app.clipboard.copy(String::new());
    draw_screen(&mut app);
    mouse(&mut app, down, title.x + title.width, title.y);
    assert_eq!(app.clipboard.paste(), "");

    let root = std::env::temp_dir().join("pc_click_title_repo");
    let mut status = git::parse_status(b"# branch.oid abc\0? a.txt\0");
    status.root = root.clone();
    app.left.git.set_view(&dir, status, "");
    app.left.open_changes();
    draw_screen(&mut app);
    let title = app.pane_hits(app::Side::Left).title;
    mouse(&mut app, down, title.x, title.y);
    assert_eq!(app.clipboard.paste(), root.to_string_lossy());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A click on the path in the quick view's title copies the full path
/// of the file shown — in the Changes view, the changed file's — and
/// gives the quick view the keyboard.
#[test]
fn a_click_on_the_quick_views_path_copies_the_file_shown() {
    let (mut app, dir) = app_on_a_file("click_preview_title", "x\n", false);
    press(&mut app, KeyCode::F(3));
    assert!(app.quick_view && !app.preview_focus);
    draw_screen(&mut app);
    let title = app.preview_title;
    assert!(title.width > 0);
    assert!(app.right_pane_area.contains(title.as_position()));
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(&mut app, down, title.x, title.y);
    assert!(app.preview_focus, "it has the keyboard");
    let file = dir.join("a.txt").to_string_lossy().into_owned();
    assert_eq!(app.clipboard.paste(), file);
    assert!(app.error_dialog.is_none());
    // Past the path, on the border: nothing more.
    app.clipboard.copy(String::new());
    draw_screen(&mut app);
    mouse(&mut app, down, title.x + title.width, title.y);
    assert_eq!(app.clipboard.paste(), "");

    // A diff in the Changes view: the changed file, under the root.
    let root = std::env::temp_dir().join("pc_click_preview_title_repo");
    let mut status = git::parse_status(b"# branch.oid abc\0? a.txt\0");
    status.root = root.clone();
    app.left.git.set_view(&dir, status, "");
    app.left.open_changes();
    draw_screen(&mut app);
    let title = app.preview_title;
    mouse(&mut app, down, title.x, title.y);
    assert_eq!(app.clipboard.paste(), root.join("a.txt").to_string_lossy());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A click on the path in the editor's title copies the edited file's
/// full path and gives the editor the keyboard; an untitled text has
/// none to copy.
#[test]
fn a_click_on_the_editors_path_copies_it() {
    let (mut app, dir) = app_on_a_file("click_editor_title", "x\n", true);
    to_the_list(&mut app);
    assert!(app.list_focus);
    draw_screen(&mut app);
    let title = app.editor_title;
    assert!(title.width > 0);
    assert!(app.editor_area.contains(title.as_position()));
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(&mut app, down, title.x + title.width - 1, title.y);
    assert!(!app.list_focus, "the editor has the keyboard");
    let file = dir.join("a.txt").to_string_lossy().into_owned();
    assert_eq!(app.clipboard.paste(), file);
    assert_eq!(app.flash.as_ref().unwrap().0, format!("Copied: {file}"));

    // Full screen alike.
    app.clipboard.copy(String::new());
    app.editor.as_mut().unwrap().full_screen = true;
    draw_screen(&mut app);
    let title = app.editor_title;
    assert!(title.width > 0);
    mouse(&mut app, down, title.x, title.y);
    assert_eq!(app.clipboard.paste(), file);

    app.clipboard.copy(String::new());
    app.editor.as_mut().unwrap().untitled = true;
    draw_screen(&mut app);
    assert_eq!(app.editor_title, ratatui::layout::Rect::default());
    app.copy_editor_title_path();
    assert_eq!(app.clipboard.paste(), "");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A row of the last drawn screen.
fn screen_row(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>, y: u16) -> String {
    let buf = terminal.backend().buffer();
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

/// "Copied: …" from a click on a path at the top shows at the top too:
/// on the menu bar right of its last title, the bottom row left alone.
/// Without the bar (the focus mode editor), at the right end of the top
/// row; on the bottom row only when even that's too narrow.
#[test]
fn a_copied_path_shows_on_the_menu_bar_right_of_its_titles() {
    let (mut app, dir) = app_on_a_file("copied_top", "x\n", false);
    app.editor_focus_mode = false;
    draw_screen(&mut app);
    let title = app.pane_hits(app::Side::Left).title;
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(&mut app, down, title.x, title.y);
    assert!(app.flash.is_some() && app.flash_at_top);
    let terminal = draw_screen(&mut app);
    let top = screen_row(&terminal, 0);
    let right = top.find(" Right ").unwrap() + " Right ".len();
    // 80 columns: the path's end, as much as fits.
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    assert!(top[right..].starts_with("  Copied: "), "{top:?}");
    assert!(top.ends_with(&format!("{name} ")), "{top:?}");
    // In the bar's highlight, a cell past the title.
    let buf = terminal.backend().buffer();
    let x = top[..right].chars().count() as u16;
    assert_eq!(buf[(x, 0)].symbol(), " ");
    assert_ne!(buf[(x + 1, 0)].bg, buf[(x, 0)].bg, "{top:?}");
    assert!(!screen_row(&terminal, 23).contains("Copied"));
    assert!(!app.fn_key_tiles.is_empty(), "the F-key bar takes clicks");

    // A long one keeps what it is and the path's end, inside the bar.
    let long = format!("Copied: /{}/end.txt", "d".repeat(100));
    app.flash_on_menu_bar(long);
    let top = screen_row(&draw_screen(&mut app), 0);
    assert!(top.contains(" Right   Copied: \u{2026}"), "{top:?}");
    assert!(top.trim_end().ends_with("/end.txt"), "{top:?}");
    assert!(top.ends_with(' '), "{top:?}");

    // Any other flash stays at the bottom.
    app.flash("Saved".to_string());
    let terminal = draw_screen(&mut app);
    assert!(!screen_row(&terminal, 0).contains("Saved"));
    assert!(screen_row(&terminal, 23).starts_with(" Saved"));

    // The full-screen editor has the bar, and the path's on its title.
    app.run_action(Action::Edit).unwrap();
    app.editor.as_mut().unwrap().full_screen = true;
    draw_screen(&mut app);
    let title = app.editor_title;
    mouse(&mut app, down, title.x, title.y);
    let terminal = draw_screen(&mut app);
    let file = dir.join("a.txt").to_string_lossy().into_owned();
    let top = screen_row(&terminal, 0);
    assert!(top.contains(" Right   Copied: "), "{top:?}");
    assert!(
        top.ends_with(&format!("{}a.txt ", std::path::MAIN_SEPARATOR)),
        "{top:?}"
    );
    assert!(!screen_row(&terminal, 23).contains("Copied"));

    // Focus mode: no bar till the menu opens, so at the right end of the
    // editor's top border, over its title, inside the corners.
    app.editor_focus_mode = true;
    draw_screen(&mut app);
    let title = app.editor_title;
    mouse(&mut app, down, title.x, title.y);
    let terminal = draw_screen(&mut app);
    let top = screen_row(&terminal, 0);
    // Less the corner, whichever its border.
    let inside = |top: &str| top[..top.len() - top.chars().last().unwrap().len_utf8()].to_string();
    let flash = format!(" Copied: {file} ");
    let fits = flash.chars().count() <= 78;
    if fits {
        assert!(inside(&top).ends_with(&flash), "{top:?}");
    } else {
        assert!(top.contains(" Copied: \u{2026}"), "{top:?}");
        assert!(
            inside(&top).ends_with(&format!("{}a.txt ", std::path::MAIN_SEPARATOR)),
            "{top:?}"
        );
    }
    // In the menu bar's highlight, not the border's.
    let buf = terminal.backend().buffer();
    let x = top.chars().position(|c| c == 'C').unwrap() as u16;
    assert_ne!(buf[(x, 0)].bg, buf[(0, 0)].bg, "{top:?}");
    assert!(!screen_row(&terminal, 23).contains("Copied"));
    // A long path gives way from the left.
    let long = format!("Copied: /{}/end.txt", "d".repeat(100));
    app.flash_on_menu_bar(long);
    let top = screen_row(&draw_screen(&mut app), 0);
    assert!(top.contains(" Copied: \u{2026}"), "{top:?}");
    assert!(inside(&top).ends_with("/end.txt "), "{top:?}");
    assert_eq!(top.chars().count(), 80);
    // Too narrow even for that: the bottom row.
    app.flash_on_menu_bar("Copied: /tmp/x".to_string());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 24)).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert!(!screen_row(&terminal, 0).contains("Copied"));
    assert!(screen_row(&terminal, 23).starts_with(" Copied: "));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A menu bar with too little room past its titles leaves the toast on
/// the bottom row.
#[test]
fn a_copied_path_goes_to_the_bottom_row_on_a_narrow_screen() {
    let (mut app, dir) = app_on_a_file("copied_narrow", "x\n", false);
    app.flash_on_menu_bar("Copied: /tmp/x".to_string());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 24)).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert!(!screen_row(&terminal, 0).contains("Copied"));
    assert!(screen_row(&terminal, 23).starts_with(" Copied: /tmp/x"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `pce` has a menu bar of its own: the toast goes right of its last
/// title.
#[test]
fn pce_shows_a_copied_path_right_of_its_last_menu_title() {
    let (mut app, dir) = pce_on("copied_top", "a.txt", Some("x\n"));
    app.editor_focus_mode = false;
    draw_screen(&mut app);
    let title = app.editor_title;
    assert!(title.width > 0);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        title.x,
        title.y,
    );
    let terminal = draw_screen(&mut app);
    let top = screen_row(&terminal, 0);
    assert!(top.contains(" Command   Copied: "), "{top:?}");
    assert!(
        top.ends_with(&format!("{}a.txt ", std::path::MAIN_SEPARATOR)),
        "{top:?}"
    );
    assert!(!screen_row(&terminal, 23).contains("Copied"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A flash message shows on the bottom row, over the F-key bar (whose
/// tiles take no clicks meanwhile), and goes by itself in time, or with
/// the next key or click.
#[test]
fn a_flash_message_shows_on_the_bottom_row_and_goes_by_itself() {
    let (mut app, dir) = app_on_a_file("flash", "x\n", false);
    let bottom = |terminal: &ratatui::Terminal<ratatui::backend::TestBackend>| {
        let buf = terminal.backend().buffer();
        (0..buf.area.width)
            .map(|x| buf[(x, buf.area.height - 1)].symbol())
            .collect::<String>()
    };
    app.flash("Copied: /tmp/x".to_string());
    let terminal = draw_screen(&mut app);
    assert!(
        bottom(&terminal).starts_with(" Copied: /tmp/x"),
        "{}",
        bottom(&terminal)
    );
    assert!(app.fn_key_tiles.is_empty());
    // The time it's waited for, then gone.
    let now = Instant::now();
    let left = app.flash_left(now).unwrap();
    assert!(left <= app::FLASH_FOR && left > Duration::ZERO);
    app.expire_flash(now);
    assert!(app.flash.is_some());
    app.expire_flash(now + app::FLASH_FOR);
    assert!(app.flash.is_none());
    let terminal = draw_screen(&mut app);
    assert!(!bottom(&terminal).contains("Copied"));
    assert!(!app.fn_key_tiles.is_empty());

    // A long one keeps what it is and the path's end.
    let long = format!("Copied: /{}/end.txt", "d".repeat(100));
    app.flash(long);
    let row = bottom(&draw_screen(&mut app));
    assert!(row.starts_with(" Copied: \u{2026}"), "{row}");
    assert!(row.trim_end().ends_with("/end.txt"), "{row}");

    // Over the full-screen editor's bottom border too.
    app.run_action(Action::Edit).unwrap();
    app.editor.as_mut().unwrap().full_screen = true;
    app.flash("Copied: /tmp/x".to_string());
    assert!(bottom(&draw_screen(&mut app)).starts_with(" Copied: /tmp/x"));

    // A key or a click takes it away; a wheel or a move doesn't.
    mouse(&mut app, MouseEventKind::Moved, 5, 5);
    mouse(&mut app, MouseEventKind::ScrollDown, 5, 5);
    assert!(app.flash.is_some());
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 5, 5);
    assert!(app.flash.is_none());
    app.flash("Copied: /tmp/x".to_string());
    press(&mut app, KeyCode::Down);
    assert!(app.flash.is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_click_on_the_other_pane_gives_it_the_keyboard_and_a_right_click_tags() {
    let (mut app, dir) = app_on_a_long_list("click_other_pane");
    let right = app::Side::Right;
    let f03 = entry_index(&app.right, "f03.txt");
    assert!(click_row(&mut app, right, f03, MouseButton::Left).contains("f03.txt"));
    assert_eq!(app.active, right);
    assert_eq!(app.right.selected, f03);

    // Tagged and untagged, the cursor staying where it was; `..` never.
    let f05 = entry_index(&app.right, "f05.txt");
    click_row(&mut app, right, f05, MouseButton::Right);
    assert_eq!(app.right.selected, f03);
    assert!(app.right.marked.contains("f05.txt"));
    click_row(&mut app, right, f05, MouseButton::Right);
    assert!(app.right.marked.is_empty());
    click_row(&mut app, right, 0, MouseButton::Right);
    assert!(app.right.marked.is_empty() && app.right.selected == f03);

    // Back on the left pane's border: it gets the keyboard, its cursor
    // stays where it was.
    let selected = app.left.selected;
    draw_screen(&mut app);
    let area = app.left_pane_area;
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.x,
        area.y,
    );
    assert_eq!(app.active, app::Side::Left);
    assert_eq!(app.left.selected, selected);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_click_on_a_column_header_sorts_by_it_and_again_the_other_way() {
    let (mut app, dir) = app_on_a_long_list("click_headers");
    app.active = app::Side::Right;
    let header = |app: &mut App, key: pane::SortKey| {
        let terminal = draw_screen(app);
        let &(rect, _) = app
            .pane_hits(app::Side::Left)
            .headers
            .iter()
            .find(|(_, k)| *k == key)
            .unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (rect.x..rect.right())
            .map(|x| buf[(x, rect.y)].symbol().to_string())
            .collect();
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(app, down, rect.x + rect.width / 2, rect.y);
        text
    };
    assert_eq!(header(&mut app, pane::SortKey::Size).trim(), "Size");
    assert_eq!(app.active, app::Side::Left);
    assert_eq!(app.left.sort_key, pane::SortKey::Size);
    let reversed = app.left.sort_reversed;
    assert!(header(&mut app, pane::SortKey::Size).contains("Size"));
    assert_ne!(app.left.sort_reversed, reversed);
    assert!(header(&mut app, pane::SortKey::Modified).contains("Date"));
    assert_eq!(app.left.sort_key, pane::SortKey::Modified);
    assert!(header(&mut app, pane::SortKey::Name).contains("Name"));
    assert_eq!(app.left.sort_key, pane::SortKey::Name);
    assert_eq!(app.right.sort_key, pane::SortKey::Name);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_click_on_the_quick_view_gives_it_the_keyboard_and_nothing_else() {
    let (mut app, dir) = app_on_a_long_list("click_quick_view");
    press(&mut app, KeyCode::F(3));
    assert!(app.quick_view && !app.preview_focus);
    draw_screen(&mut app);
    assert!(app.pane_hits(app::Side::Right).targets.is_empty());
    let area = app.right_pane_area;
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(&mut app, down, area.x + 5, area.y + 3);
    assert!(app.preview_focus);
    assert_eq!(app.active, app::Side::Left);
    let f01 = entry_index(&app.left, "f01.txt");
    click_row(&mut app, app::Side::Left, f01, MouseButton::Left);
    assert!(!app.preview_focus);
    assert_eq!(app.left.selected, f01);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// One notch of the wheel over `side`'s rows (past the debounce), then a
/// fresh frame; says where the rows start now and how far they can go.
fn wheel_pane(app: &mut App, side: app::Side, down: bool) -> (usize, usize) {
    std::thread::sleep(std::time::Duration::from_millis(25));
    let rows = app.pane_hits(side).rows;
    let kind = if down {
        MouseEventKind::ScrollDown
    } else {
        MouseEventKind::ScrollUp
    };
    mouse(app, kind, rows.x + 2, rows.y + rows.height / 2);
    draw_screen(app);
    let hits = app.pane_hits(side);
    (hits.offset, hits.max_offset)
}

/// Whether the last frame shows entry `idx` of `side`'s list.
fn shows(app: &App, side: app::Side, idx: usize) -> bool {
    app.pane_hits(side).targets.contains(&Some(idx))
}

/// The wheel scrolls the list under it, the active one or the other,
/// `WHEEL_LINES` a notch and no further than its ends, leaving the cursor,
/// the active pane and the keyboard alone; a click picks what's shown, and
/// the next key brings the cursor back into sight.
#[test]
fn the_wheel_scrolls_a_list_and_leaves_the_cursor_and_the_keyboard() {
    let (mut app, dir) = app_on_a_long_list("wheel_list");
    let (left, right) = (app::Side::Left, app::Side::Right);
    press(&mut app, KeyCode::Home);
    draw_screen(&mut app);
    assert_eq!(app.pane_hits(left).offset, 0);

    let (offset, max) = wheel_pane(&mut app, left, true);
    assert_eq!(offset, app::WHEEL_LINES);
    assert_eq!(app.left.selected, 0);
    assert!(!shows(&app, left, 0));
    assert_eq!(app.active, left);
    // The other pane: scrolled too, still not the active one.
    let right_selected = app.right.selected;
    assert_eq!(wheel_pane(&mut app, right, true).0, app::WHEEL_LINES);
    assert_eq!(app.active, left);
    assert_eq!(app.right.selected, right_selected);
    assert_eq!(app.pane_hits(left).offset, app::WHEEL_LINES);

    // Held to the ends.
    assert!(max > app::WHEEL_LINES);
    for _ in 0..max {
        wheel_pane(&mut app, left, true);
    }
    assert_eq!(app.pane_hits(left).offset, max);
    for _ in 0..max {
        wheel_pane(&mut app, left, false);
    }
    assert_eq!(app.pane_hits(left).offset, 0);

    // A key: Home on a cursor already there brings it back into sight.
    for _ in 0..3 {
        wheel_pane(&mut app, left, true);
    }
    assert!(!shows(&app, left, 0));
    press(&mut app, KeyCode::Home);
    draw_screen(&mut app);
    assert!(shows(&app, left, 0));
    assert_eq!(app.pane_hits(left).offset, 0);
    // So does Down, the view moving only as far as it needs.
    wheel_pane(&mut app, left, true);
    wheel_pane(&mut app, left, true);
    press(&mut app, KeyCode::Down);
    draw_screen(&mut app);
    assert_eq!(app.left.selected, 1);
    assert_eq!(app.pane_hits(left).offset, 1);

    // A click after the wheel picks the row it lands on, and the view
    // stays where it is.
    let (offset, _) = wheel_pane(&mut app, left, true);
    let lowest = app.pane_hits(left).targets.iter().flatten().max().copied();
    let lowest = lowest.unwrap();
    assert!(lowest >= offset + app::WHEEL_LINES);
    let name = app.left.entries[lowest].name.clone();
    assert!(click_row(&mut app, left, lowest, MouseButton::Left).contains(&name));
    assert_eq!(app.left.selected, lowest);
    draw_screen(&mut app);
    assert_eq!(app.pane_hits(left).offset, offset);
    // On the other pane's: that pane is the active one then.
    let (_, max) = wheel_pane(&mut app, right, true);
    let last = app.right.entries.len() - 1;
    for _ in 0..max {
        wheel_pane(&mut app, right, true);
    }
    let name = app.right.entries[last].name.clone();
    assert!(click_row(&mut app, right, last, MouseButton::Left).contains(&name));
    assert_eq!((app.active, app.right.selected), (right, last));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// In the tree, beside the editor and over the quick view: the wheel
/// scrolls the list under it without the cursor, the quick view as before.
#[test]
fn the_wheel_scrolls_the_tree_the_list_beside_the_editor_and_the_quick_view() {
    let (mut app, dir) = app_on_a_long_list("wheel_tree");
    let left = app::Side::Left;
    app.left.set_tree(true).unwrap();
    press(&mut app, KeyCode::Home);
    draw_screen(&mut app);
    assert_eq!(wheel_pane(&mut app, left, true).0, app::WHEEL_LINES);
    assert_eq!(app.left.selected, 0);
    press(&mut app, KeyCode::Up);
    draw_screen(&mut app);
    assert!(shows(&app, left, 0));

    // The quick view on the right scrolls; the list stays as it is.
    press(&mut app, KeyCode::F(3));
    draw_screen(&mut app);
    wheel_pane(&mut app, app::Side::Right, true);
    assert_eq!(app.pane_hits(left).offset, 0);
    assert_eq!(app.active, left);
    assert!(!app.preview_focus);
    press(&mut app, KeyCode::F(3));
    assert!(!app.quick_view);

    // Beside the editor, with the editor's keyboard.
    app.left.select_name("a.txt");
    app.run_action(Action::Edit).unwrap();
    assert!(app.editor.is_some() && !app.list_focus);
    draw_screen(&mut app);
    let selected = app.left.selected;
    assert_eq!(wheel_pane(&mut app, left, true).0, app::WHEEL_LINES);
    assert_eq!(app.left.selected, selected);
    assert!(app.editor.is_some() && !app.list_focus);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The Changes view scrolls under the wheel as a listing does, headers
/// and all, the cursor staying on its row until a key or a click.
#[test]
fn the_wheel_scrolls_the_changes_view() {
    let (mut app, dir) = app_on_a_file("wheel_changes", "x\n", false);
    let mut raw = b"# branch.oid abc\0# branch.head master\0".to_vec();
    for n in 0..30 {
        raw.extend_from_slice(format!("? n{n:02}.txt\0").as_bytes());
    }
    let mut status = crate::git::parse_status(&raw);
    status.root = dir.clone();
    app.left.git.set_view(&dir, status, "");
    app.left.open_changes();
    let left = app::Side::Left;
    let selected = |app: &App| app.left.changes.as_ref().unwrap().selected;
    draw_screen(&mut app);
    assert_eq!(selected(&app), 0);
    assert!(shows(&app, left, 0));

    let (offset, max) = wheel_pane(&mut app, left, true);
    assert_eq!(offset, app::WHEEL_LINES);
    assert_eq!(selected(&app), 0);
    assert!(!shows(&app, left, 0));
    for _ in 0..max {
        wheel_pane(&mut app, left, true);
    }
    assert_eq!(app.pane_hits(left).offset, max);
    assert!(shows(&app, left, 29));
    assert_eq!(selected(&app), 0);

    // A click picks the row shown.
    assert!(click_row(&mut app, left, 25, MouseButton::Left).contains("n25.txt"));
    assert_eq!(selected(&app), 25);
    // A key brings the cursor back, its header with it.
    wheel_pane(&mut app, left, false);
    for _ in 0..max {
        wheel_pane(&mut app, left, false);
    }
    assert!(!shows(&app, left, 25));
    press(&mut app, KeyCode::Down);
    draw_screen(&mut app);
    assert_eq!(selected(&app), 26);
    assert!(shows(&app, left, 26));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Group headers take no clicks, nor does a right click,
/// a double click goes into a commit and out by its `..`, and to a file.
#[test]
fn the_changes_view_rows_take_clicks() {
    use crate::git::{Commit, Kind};
    use crate::git_diff::CommitFile;
    let (mut app, dir) = app_on_a_file("click_changes", "x\n", false);
    std::fs::write(dir.join("new.txt"), "").unwrap();
    let mut status = crate::git::parse_status(
        b"# branch.oid abc\0# branch.head master\0# branch.upstream origin/master\0\
# branch.ab +1 -0\0\
1 M. N... 1 1 1 a a a.txt\0? new.txt\0",
    );
    status.root = dir.clone();
    let commit = Commit {
        hash: "d1cd5790000".into(),
        short: "d1cd579".into(),
        parent: Some("p".into()),
        subject: "Short one".into(),
    };
    status.unpushed = vec![commit.clone()];
    app.left.git.set_view(&dir, status, "");
    app.left.open_changes();
    let left = app::Side::Left;
    let selected = |app: &App| app.left.changes.as_ref().unwrap().selected;

    let terminal = draw_screen(&mut app);
    let hits = app.pane_hits(left).clone();
    assert_eq!(
        hits.targets[..6],
        [None, Some(0), None, Some(1), None, Some(2)]
    );
    // On the "Untracked (1)" header: nothing.
    let down = MouseEventKind::Down(MouseButton::Left);
    let (_, row, _) = pane_row(&app, &terminal, left, 1);
    mouse(&mut app, down, hits.rows.x + 1, row - 1);
    assert_eq!(selected(&app), 0);
    click_row(&mut app, left, 1, MouseButton::Right);
    assert_eq!(selected(&app), 0);
    let text = click_row(&mut app, left, 2, MouseButton::Left);
    assert!(text.contains("d1cd579 Short one"), "{text:?}");
    assert_eq!(selected(&app), 2);
    click_row(&mut app, left, 2, MouseButton::Left);
    let entered = app.left.changes.as_mut().unwrap().commit.as_mut();
    // Done with git before its directory goes.
    entered.expect("the commit entered").wait();

    app.left.changes.as_mut().unwrap().commit = Some(pane::CommitView::with_files(
        commit,
        vec![CommitFile {
            path: "a.txt".into(),
            orig_path: None,
            letter: 'M',
            kind: Kind::Modified,
        }],
    ));
    let view = |app: &App| {
        let changes = app.left.changes.as_ref().unwrap();
        changes.commit.as_ref().map(|view| view.selected)
    };
    assert!(click_row(&mut app, left, 1, MouseButton::Left).contains("a.txt"));
    assert_eq!(view(&app), Some(1));
    assert!(click_row(&mut app, left, 0, MouseButton::Left).contains(".."));
    click_row(&mut app, left, 0, MouseButton::Left);
    assert_eq!(view(&app), None);
    assert_eq!(selected(&app), 2);

    // A double click on a file: the listing, on it.
    click_row(&mut app, left, 0, MouseButton::Left);
    click_row(&mut app, left, 0, MouseButton::Left);
    assert!(!app.left.in_changes());
    assert_eq!(app.left.selected_entry().unwrap().name, "a.txt");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn help_pages_and_the_logs_close_take_clicks() {
    let (mut app, dir) = app_on_a_file("click_help", "x\n", false);
    app.run_action(Action::Help).unwrap();
    assert_eq!(click_hit(&mut app, DialogHit::Page(2)), "\u{25cb}");
    assert_eq!(app.help_page, 2);
    assert_eq!(click_hit(&mut app, DialogHit::Page(1)), "\u{2190}");
    assert_eq!(app.help_page, 1);
    assert_eq!(click_hit(&mut app, DialogHit::Page(1)), "\u{25cf}");
    // Each mark, both arrows and the words.
    assert_eq!(app.dialog_tiles.len(), ui::HELP_PAGE_COUNT + 3);
    let (_, next) = app.dialog_tiles[ui::HELP_PAGE_COUNT + 1];
    assert_eq!(next, DialogHit::Page(2));
    click_hit(&mut app, DialogHit::Page(2));
    assert_eq!(app.help_page, 2);
    // Outside the box: still open.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 0, 12);
    assert!(app.help_open);
    assert_eq!(
        click_hit(&mut app, DialogHit::Close),
        "any other key closes"
    );
    assert!(!app.help_open);

    app.run_action(Action::ShowLogs).unwrap();
    assert!(click_hit(&mut app, DialogHit::Close).starts_with("Any key closes"));
    assert!(!app.logs_open);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// With the editor beside the list, a click on the list's rows works
/// them as without it, and one on the editor's border gives it the
/// keyboard back; the edit is kept all along.
#[test]
fn the_list_beside_the_editor_takes_row_clicks() {
    let (mut app, dir) = editing_beside_a_list("click_beside_editor");
    let left = app::Side::Left;
    let b = entry_index(&app.left, "b.txt");
    assert!(click_row(&mut app, left, b, MouseButton::Left).contains("b.txt"));
    assert!(app.list_focus);
    assert_eq!(app.left.selected, b);
    click_row(&mut app, left, b, MouseButton::Right);
    assert!(app.left.marked.contains("b.txt"));
    assert_eq!(app.left.selected, b);
    let area = app.editor_area;
    let down = MouseEventKind::Down(MouseButton::Left);
    mouse(&mut app, down, area.x + area.width / 2, area.y);
    assert!(!app.list_focus);
    let editor = app.editor.as_ref().unwrap();
    assert!(editor.is_modified() && editor.file_name() == "a.txt");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The screen's text, row by row.
fn screen_rows(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> Vec<String> {
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect()
        })
        .collect()
}

#[test]
fn dragging_the_divider_moves_it_and_keeps_it_for_the_next_start() {
    let config = std::env::temp_dir().join(format!("pc_test_split_cfg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&config);
    std::fs::create_dir_all(&config).unwrap();
    state::test_dir::set(Some(config.clone()));
    let (mut app, dir) = app_on_a_long_list("drag_split");
    app.active = app::Side::Right;
    let (left_selected, right_selected) = (app.left.selected, app.right.selected);
    draw_screen(&mut app);
    let handle = app.split_handle;
    assert_eq!((handle.x, handle.width), (39, 2));
    assert_eq!(app.left_pane_area.width, 40);

    // Pressed on a row's height: no row picked, no focus moved.
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    mouse(&mut app, down, 39, 5);
    assert_eq!(
        (app.left.selected, app.right.selected),
        (left_selected, right_selected)
    );
    assert_eq!(app.active, app::Side::Right);
    mouse(&mut app, drag, 55, 6);
    draw_screen(&mut app);
    // The left side's border went where the pointer is, drawn live.
    assert_eq!(app.left_pane_area.width, 56);
    assert_eq!(app.right_pane_area.x, 56);
    assert!(!config.join("split").exists(), "saved on release");
    mouse(&mut app, up, 55, 6);
    assert_eq!(app.split_drag, None);
    let saved = std::fs::read_to_string(config.join("split")).unwrap();
    assert_eq!(saved.trim(), app.split.to_string());
    assert_eq!(App::new().unwrap().split, app.split);

    // Grabbed by the right side's border: no jump on the press.
    draw_screen(&mut app);
    mouse(&mut app, down, 56, 3);
    mouse(&mut app, drag, 56, 3);
    mouse(&mut app, up, 56, 3);
    draw_screen(&mut app);
    assert_eq!(app.left_pane_area.width, 56);

    // Each side keeps its minimum width, however far the drag goes.
    mouse(&mut app, down, 55, 3);
    mouse(&mut app, drag, 2, 3);
    draw_screen(&mut app);
    assert_eq!(app.left_pane_area.width, ui::MIN_SIDE_WIDTH);
    mouse(&mut app, drag, 79, 3);
    draw_screen(&mut app);
    assert_eq!(app.right_pane_area.width, ui::MIN_SIDE_WIDTH);
    // Back to the middle: equal again, so Options > Equal Panes is greyed.
    mouse(&mut app, drag, 39, 3);
    mouse(&mut app, up, 39, 3);
    assert_eq!(app.split, app::EQUAL_SPLIT);
    assert!(!app.action_enabled(Action::EqualPanes));
    // Options > Equal Panes is kept as well.
    app.set_split(700);
    app.run_action(Action::EqualPanes).unwrap();
    let saved = std::fs::read_to_string(config.join("split")).unwrap();
    assert_eq!(saved.trim(), "500");
    assert_eq!(
        (app.left.selected, app.right.selected),
        (left_selected, right_selected)
    );

    state::test_dir::set(None);
    std::fs::remove_dir_all(&config).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_double_click_on_the_divider_puts_it_back_in_the_middle_and_keeps_it() {
    let config =
        std::env::temp_dir().join(format!("pc_test_split_reset_cfg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&config);
    std::fs::create_dir_all(&config).unwrap();
    state::test_dir::set(Some(config.clone()));
    let (mut app, dir) = app_on_a_long_list("split_reset");
    app.set_split(700);
    draw_screen(&mut app);
    let handle = app.split_handle;
    let (left_selected, right_selected) = (app.left.selected, app.right.selected);
    let active = app.active;

    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    mouse(&mut app, down, handle.x, 5);
    mouse(&mut app, up, handle.x, 5);
    assert_eq!(app.split, 700, "one click moves nothing");
    mouse(&mut app, down, handle.x, 5);
    assert_eq!(app.split, app::EQUAL_SPLIT);
    // The rest of the double click moves nothing, picks nothing.
    mouse(&mut app, drag, handle.x + 3, 5);
    mouse(&mut app, up, handle.x + 3, 5);
    assert_eq!(app.split, app::EQUAL_SPLIT);
    assert_eq!(app.split_drag, None);
    assert_eq!(
        (app.left.selected, app.right.selected, app.active),
        (left_selected, right_selected, active)
    );
    let saved = std::fs::read_to_string(config.join("split")).unwrap();
    assert_eq!(saved.trim(), "500");
    draw_screen(&mut app);
    assert_eq!(app.left_pane_area.width, 40);

    // Two presses with a drag between are two drags, not a double click.
    let handle = app.split_handle;
    mouse(&mut app, down, handle.x, 5);
    mouse(&mut app, drag, handle.x + 10, 5);
    mouse(&mut app, up, handle.x + 10, 5);
    draw_screen(&mut app);
    let moved = app.split;
    assert_ne!(moved, app::EQUAL_SPLIT);
    let handle = app.split_handle;
    mouse(&mut app, down, handle.x, 5);
    mouse(&mut app, up, handle.x, 5);
    assert_eq!(app.split, moved);

    state::test_dir::set(None);
    std::fs::remove_dir_all(&config).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_divider_drags_beside_the_editor_without_selecting_text() {
    let (mut app, dir) = editing_beside_a_list("drag_split_editor");
    draw_screen(&mut app);
    let cursor = app.editor.as_ref().unwrap().cursor();
    assert_eq!(app.editor.as_ref().unwrap().selection(), None);
    assert!(!app.list_focus);
    let handle = app.split_handle;
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        handle.x + 1,
        4,
    );
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 30, 4);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 30, 4);
    let terminal = draw_screen(&mut app);
    assert_eq!(app.left_pane_area.width, 30);
    assert_eq!(app.editor_area, app.right_pane_area);
    assert_eq!(app.editor.as_ref().unwrap().cursor(), cursor);
    assert_eq!(app.editor.as_ref().unwrap().selection(), None);
    assert!(!app.list_focus);
    let rows = screen_rows(&terminal);
    assert!(rows.iter().any(|row| row.contains("jeden")), "{rows:#?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn options_equal_panes_puts_the_divider_back_in_the_middle() {
    let (mut app, dir) = editing_beside_a_list("equal_panes");
    assert!(!app.action_enabled(Action::EqualPanes), "greyed when equal");
    app.split = 700;
    assert!(
        app.action_enabled(Action::EqualPanes),
        "with the editor's keyboard too"
    );
    app.run_action(Action::EqualPanes).unwrap();
    assert_eq!(app.split, app::EQUAL_SPLIT);
    assert!(!app.action_enabled(Action::EqualPanes));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every side-by-side view, with either side at its narrowest.
#[test]
fn an_unequal_split_draws_every_side_by_side_view() {
    let (mut app, dir) = app_on_a_long_list("split_views");
    let narrow = ui::MIN_SIDE_WIDTH;
    for split in [1, 999] {
        app.split = split;
        let (narrow_side, wide_side) = if split < 500 {
            (app::Side::Left, app::Side::Right)
        } else {
            (app::Side::Right, app::Side::Left)
        };
        // Two listings: the wide one keeps its Date and Time columns.
        let terminal = draw_screen(&mut app);
        let rows = screen_rows(&terminal);
        let (narrow_area, wide_area) = match narrow_side {
            app::Side::Left => (app.left_pane_area, app.right_pane_area),
            app::Side::Right => (app.right_pane_area, app.left_pane_area),
        };
        assert_eq!(narrow_area.width, narrow, "{rows:#?}");
        assert_eq!(wide_area.width, 80 - narrow);
        let wide_headers: Vec<_> = app
            .pane_hits(wide_side)
            .headers
            .iter()
            .map(|&(_, key)| key)
            .collect();
        assert!(wide_headers.contains(&pane::SortKey::Modified), "{rows:#?}");
        let (_, _, text) = pane_row(&app, &terminal, narrow_side, 1);
        assert!(text.contains("f0") || text.contains("sub"), "{text:?}");

        // A listing beside the quick view, either way round.
        app.active = wide_side;
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view);
        let rows = screen_rows(&draw_screen(&mut app));
        assert!(app.preview_visible_width > 0, "{rows:#?}");
        press(&mut app, KeyCode::F(3));
        app.active = narrow_side;
        press(&mut app, KeyCode::F(3));
        draw_screen(&mut app);
        assert!(app.quick_view);
        press(&mut app, KeyCode::Esc);
        if app.quick_view {
            press(&mut app, KeyCode::F(3));
        }
        assert!(!app.quick_view);

        // The editor beside the listing, on either side.
        for (list_side, editor_width) in [(narrow_side, 80 - narrow), (wide_side, narrow)] {
            app.active = list_side;
            let name = entry_index(app.pane_mut(list_side), "a.txt");
            app.pane_mut(list_side).selected = name;
            app.run_action(Action::Edit).unwrap();
            assert!(app.editor.is_some());
            let terminal = draw_screen(&mut app);
            let rows = screen_rows(&terminal);
            assert_eq!(app.editor_area.width, editor_width, "{rows:#?}");
            let text = app.editor_text_area;
            let first = &terminal.backend().buffer()[(text.x, text.y)];
            assert_eq!(first.symbol(), "x", "{rows:#?}");
            app.run_action(Action::Close).unwrap();
            assert!(app.editor.is_none());
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A click on a column header sorts by it, and again the other way;
/// while sorted by type, the Name header (showing "Type") turns that
/// sort around instead of going back to sorting by name.
#[test]
fn the_name_header_reverses_a_sort_by_type() {
    let (mut app, dir) = app_on_a_file("header_by_type", "x", false);
    app.column_headers = true;
    app.right = pane::Pane::new(dir.clone(), false).unwrap();
    let draw = |app: &mut App| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    };
    let click_header = |app: &mut App, side, column: usize| {
        draw(app);
        let (rect, _) = app.pane_hits(side).headers[column];
        mouse(
            app,
            MouseEventKind::Down(MouseButton::Left),
            rect.x + 1,
            rect.y,
        );
    };
    let sort = |app: &App, side| {
        let pane = app.pane_ref(side);
        (pane.sort_key, pane.sort_reversed)
    };
    // Size, then Size the other way, on the pane clicked.
    click_header(&mut app, app::Side::Right, 1);
    assert_eq!(sort(&app, app::Side::Right), (pane::SortKey::Size, false));
    assert_eq!(app.active, app::Side::Right);
    click_header(&mut app, app::Side::Right, 1);
    assert_eq!(sort(&app, app::Side::Right), (pane::SortKey::Size, true));
    assert_eq!(sort(&app, app::Side::Left), (pane::SortKey::Name, false));
    // By type, from the Left menu: Name's header turns it around, twice.
    app.run_action(Action::Pane(
        app::Side::Left,
        menu::PaneItem::Sort(pane::SortKey::Extension),
    ))
    .unwrap();
    click_header(&mut app, app::Side::Left, 0);
    assert_eq!(
        sort(&app, app::Side::Left),
        (pane::SortKey::Extension, true)
    );
    click_header(&mut app, app::Side::Left, 0);
    assert_eq!(
        sort(&app, app::Side::Left),
        (pane::SortKey::Extension, false)
    );
    // Sorted by name, Name's header turns that around as before.
    app.run_action(Action::Pane(
        app::Side::Left,
        menu::PaneItem::Sort(pane::SortKey::Name),
    ))
    .unwrap();
    click_header(&mut app, app::Side::Left, 0);
    assert_eq!(sort(&app, app::Side::Left), (pane::SortKey::Name, true));
    std::fs::remove_dir_all(&dir).unwrap();
}

fn press_mod(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    handle_key(app, code, modifiers).unwrap();
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn the_command_line_edits_at_its_cursor() {
    let (mut app, dir) = app_on_a_long_list("command_line_cursor");
    let selected = app.left.selected;
    type_text(&mut app, "ls /tmp");
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.command_line.cursor(), 3);
    type_text(&mut app, "-l ");
    assert_eq!(app.command_line.text(), "ls -l /tmp");
    // Backspace before the cursor, Delete at it.
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.command_line.text(), "ls -l/tmp");
    press(&mut app, KeyCode::Delete);
    assert_eq!(app.command_line.text(), "ls -ltmp");
    assert_eq!(app.command_line.cursor(), 5);
    press(&mut app, KeyCode::Home);
    assert_eq!(app.command_line.cursor(), 0);
    press(&mut app, KeyCode::Delete);
    assert_eq!(app.command_line.text(), "s -ltmp");
    press(&mut app, KeyCode::End);
    assert_eq!(app.command_line.cursor(), 7);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.command_line.cursor(), 7, "stays at the end");
    // The pane's cursor never moved.
    assert_eq!(app.left.selected, selected);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ctrl_arrows_jump_by_word_on_the_command_line() {
    let (mut app, dir) = app_on_a_file("command_line_words", "", false);
    type_text(&mut app, "git log --oneline");
    press_mod(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
    assert_eq!(app.command_line.cursor(), 10, "start of oneline");
    press_mod(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
    assert_eq!(app.command_line.cursor(), 8, "start of --");
    press_mod(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
    assert_eq!(app.command_line.cursor(), 4, "start of log");
    press_mod(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
    assert_eq!(app.command_line.cursor(), 8);
    press(&mut app, KeyCode::Home);
    press_mod(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
    assert_eq!(app.command_line.cursor(), 4);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn with_nothing_typed_home_and_end_stay_the_panes() {
    let (mut app, dir) = app_on_a_long_list("command_line_empty_keys");
    press(&mut app, KeyCode::End);
    assert_eq!(app.left.selected, app.left.entries.len() - 1);
    press(&mut app, KeyCode::Home);
    assert_eq!(app.left.selected, 0);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Delete);
    assert!(app.command_line.is_empty());
    // Typed and cleared again: the pane has them back.
    type_text(&mut app, "x");
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::End);
    assert_eq!(app.left.selected, app.left.entries.len() - 1);
    // Up/Down stay the pane's even with something typed.
    type_text(&mut app, "x");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.left.selected, app.left.entries.len() - 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn enter_runs_the_command_line_as_edited() {
    let (mut app, dir) = app_on_a_file("command_line_enter", "", false);
    type_text(&mut app, "eco hi");
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    type_text(&mut app, "h");
    press(&mut app, KeyCode::Enter);
    match app.external_request.take() {
        Some(app::ExternalRequest::Shell { command, .. }) => assert_eq!(command, "echo hi"),
        _ => panic!("no shell request"),
    }
    assert!(app.command_line.is_empty());
    assert_eq!(app.command_line.cursor(), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_click_on_the_command_line_puts_its_cursor_there() {
    let (mut app, dir) = app_on_a_file("command_line_click", "", false);
    type_text(&mut app, "echo hello");
    draw_screen(&mut app);
    let (area, start) = app.command_line_hit.expect("typed text drawn");
    assert_eq!(start, 0);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.x + 2,
        area.y,
    );
    assert_eq!(app.command_line.cursor(), 2);
    // Past the end: after the last character.
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.right() - 1,
        area.y,
    );
    assert_eq!(app.command_line.cursor(), 10);
    assert_eq!(app.command_line.text(), "echo hello");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A left pane in the tree on `dir/{src/{ui/tests.rs, app.rs}, Cargo.toml}`,
/// drawn on an 80×20 screen.
fn tree_app(name: &str) -> (App, PathBuf) {
    let dir = fs_ops::test_dir(&format!("pc_test_main_tree_{name}"));
    std::fs::create_dir_all(dir.join("src/ui")).unwrap();
    std::fs::write(dir.join("src/ui/tests.rs"), "t").unwrap();
    std::fs::write(dir.join("src/app.rs"), "app").unwrap();
    std::fs::write(dir.join("Cargo.toml"), "c").unwrap();
    let mut app = App::new().unwrap();
    app.left = pane::Pane::new(dir.clone(), false).unwrap();
    app.right = pane::Pane::new(dir.clone(), false).unwrap();
    app.active = app::Side::Left;
    app.left.set_tree(true).unwrap();
    app.left.select_name("src");
    (app, dir)
}

/// The left pane's half of the screen, drawn.
fn tree_screen(app: &mut App) -> Vec<String> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width / 2)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

fn selected_name(app: &App) -> &str {
    &app.left.entries[app.left.selected].name
}

/// ←/→ open and close the tree and step through it — but with text typed
/// on the command line, they move its cursor instead.
#[test]
fn arrows_work_the_tree_unless_the_command_line_has_text() {
    let (mut app, dir) = tree_app("arrows");
    press(&mut app, KeyCode::Right);
    assert!(app.left.entries.iter().any(|e| e.name == "src/app.rs"));
    press(&mut app, KeyCode::Right);
    assert_eq!(selected_name(&app), "src/ui");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    assert_eq!(selected_name(&app), "src/ui/tests.rs");
    press(&mut app, KeyCode::Left);
    assert_eq!(selected_name(&app), "src/ui");
    press(&mut app, KeyCode::Left);
    assert_eq!(selected_name(&app), "src/ui");
    assert!(!app.left.entries.iter().any(|e| e.name == "src/ui/tests.rs"));
    // Typed text: ← is the command line's.
    typed(&mut app, "ls");
    press(&mut app, KeyCode::Left);
    assert_eq!(selected_name(&app), "src/ui");
    assert_eq!(app.command_line.cursor(), 1);
    press(&mut app, KeyCode::Right);
    assert!(!app.left.entries.iter().any(|e| e.name == "src/ui/tests.rs"));
    // Cleared, ← is the tree's again.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Left);
    assert_eq!(selected_name(&app), "src");
    // Enter on a directory goes into it, as always.
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.left.real_dir(), dir.join("src"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Triangles before directories, two cells in per level; files keep the
/// names lined up; the Size/Date columns stay as they're set.
#[test]
fn the_tree_draws_triangles_and_indents_and_keeps_the_columns() {
    let (mut app, dir) = tree_app("draw");
    press(&mut app, KeyCode::Right);
    let screen = tree_screen(&mut app);
    let row = |name: &str| {
        screen
            .iter()
            .find(|line| line.contains(name))
            .unwrap_or_else(|| panic!("{name}: {screen:#?}"))
            .clone()
    };
    let src = row("\u{25be} src");
    let ui = row("\u{25b8} ui");
    let app_rs = row("app.rs");
    let cargo = row("Cargo.toml");
    // `▾ src` and `  Cargo.toml` start in the same cell; `▸ ui` two in.
    let col = |line: &str, text: &str| line[..line.find(text).unwrap()].chars().count();
    assert_eq!(col(&src, "\u{25be}"), col(&cargo, "Cargo.toml") - 2);
    assert_eq!(col(&ui, "\u{25b8}"), col(&src, "\u{25be}") + 2);
    assert_eq!(col(&app_rs, "app.rs"), col(&ui, "ui"));
    assert!(src.contains("<DIR>"), "{src}");
    assert!(app_rs.contains(" 3\u{2502}"), "{app_rs}");
    // Brief: names alone, still a tree.
    app.left.view.set_brief();
    let screen = tree_screen(&mut app);
    let line = screen.iter().find(|l| l.contains("app.rs")).unwrap();
    assert!(
        !line.contains(" 3\u{2502}") && line.contains("  app.rs"),
        "{line}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A click on a directory's triangle opens or closes it (two clicks there
/// are no double click); a double click on its name goes into it.
#[test]
fn a_click_on_the_triangle_toggles_and_a_double_click_enters() {
    let (mut app, dir) = tree_app("mouse");
    tree_screen(&mut app);
    let down = MouseEventKind::Down(MouseButton::Left);
    let rows = app.left_pane_hits.rows;
    let src_row = app.left.selected as u16 + rows.y;
    // The triangle, at the row's start.
    mouse(&mut app, down, rows.x, src_row);
    assert!(app.left.entries.iter().any(|e| e.name == "src/app.rs"));
    tree_screen(&mut app);
    mouse(&mut app, down, rows.x + 1, src_row);
    assert!(!app.left.entries.iter().any(|e| e.name == "src/app.rs"));
    assert_eq!(app.left.real_dir(), dir);
    // Open again, then a click on `ui`'s triangle (two cells in).
    mouse(&mut app, down, rows.x, src_row);
    tree_screen(&mut app);
    let ui_row = app
        .left
        .entries
        .iter()
        .position(|e| e.name == "src/ui")
        .unwrap() as u16
        + rows.y;
    mouse(&mut app, down, rows.x, ui_row);
    assert!(!app.left.entries.iter().any(|e| e.name == "src/ui/tests.rs"));
    mouse(&mut app, down, rows.x + 2, ui_row);
    assert!(app.left.entries.iter().any(|e| e.name == "src/ui/tests.rs"));
    // A double click on the name: into it.
    tree_screen(&mut app);
    mouse(&mut app, down, rows.x + 6, ui_row);
    mouse(&mut app, down, rows.x + 6, ui_row);
    assert_eq!(app.left.real_dir(), dir.join("src/ui"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Space on a Left/Right menu item applies it with the menu kept open;
/// Enter after that only closes it, and without a Space before it applies
/// and closes, as before.
#[test]
fn space_in_a_pane_menu_applies_and_keeps_it_open() {
    let (mut app, dir) = tree_app("menu_space");
    let left = app.menu_category_for('l').unwrap();
    app.open_menu_at(left);
    let items = app.menu_bar()[left].items;
    let goto = |app: &mut App, item: menu::PaneItem| {
        app.menu_item = items
            .iter()
            .position(|&a| a == Action::Pane(app::Side::Left, item))
            .unwrap();
    };
    goto(&mut app, menu::PaneItem::Size);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.menu_open && !app.left.view.size);
    goto(&mut app, menu::PaneItem::Tree);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.menu_open && !app.left.view.tree);
    goto(&mut app, menu::PaneItem::Brief);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.menu_open && app.left.view.brief);
    goto(&mut app, menu::PaneItem::Sort(pane::SortKey::Size));
    press(&mut app, KeyCode::Char(' '));
    assert!(app.menu_open && app.left.sort_key == pane::SortKey::Size);
    // Re-read waits for Enter.
    goto(&mut app, menu::PaneItem::Reread);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.menu_open);
    // After a Space, Enter is "done": it closes, Full not applied.
    goto(&mut app, menu::PaneItem::Full);
    press(&mut app, KeyCode::Enter);
    assert!(!app.menu_open && app.left.view.brief);
    // Opened again, Enter alone applies and closes.
    app.open_menu_at(left);
    goto(&mut app, menu::PaneItem::Full);
    press(&mut app, KeyCode::Enter);
    assert!(!app.menu_open && !app.left.view.brief);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The user's case: Size ticked with Space, then Enter to confirm — the
/// column stays as Space left it. The next opening starts afresh, and so
/// does another menu reached with ←/→; a click still applies.
#[test]
fn enter_after_space_in_a_pane_menu_only_closes_it() {
    let (mut app, dir) = tree_app("menu_space_enter");
    let left = app.menu_category_for('l').unwrap();
    let size = |side| Action::Pane(side, menu::PaneItem::Size);
    let goto = |app: &mut App, action: Action| {
        app.menu_item = app.menu_bar()[app.menu_category]
            .items
            .iter()
            .position(|&a| a == action)
            .unwrap();
    };
    let size_was = app.left.view.size;
    app.open_menu_at(left);
    goto(&mut app, size(app::Side::Left));
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.left.view.size, !size_was);
    press(&mut app, KeyCode::Enter);
    assert!(!app.menu_open);
    assert_eq!(app.left.view.size, !size_was, "Enter didn't toggle it back");

    // Opened again: no Space yet, so Enter applies and closes.
    app.open_menu_at(left);
    goto(&mut app, size(app::Side::Left));
    press(&mut app, KeyCode::Enter);
    assert!(!app.menu_open);
    assert_eq!(app.left.view.size, size_was);

    // Space in Left, then → to Right: a different menu, Enter applies.
    app.open_menu_at(left);
    goto(&mut app, size(app::Side::Left));
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.left.view.size, !size_was);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.menu_bar()[app.menu_category].title, "Right");
    let right_size = app.right.view.size;
    goto(&mut app, size(app::Side::Right));
    press(&mut app, KeyCode::Enter);
    assert!(!app.menu_open);
    assert_eq!(app.right.view.size, !right_size);
    assert_eq!(app.left.view.size, !size_was);

    // Space on Re-read (or a grayed-out item) applies nothing: Enter
    // still applies.
    app.open_menu_at(left);
    goto(
        &mut app,
        Action::Pane(app::Side::Left, menu::PaneItem::Reread),
    );
    press(&mut app, KeyCode::Char(' '));
    goto(&mut app, size(app::Side::Left));
    press(&mut app, KeyCode::Enter);
    assert!(!app.menu_open);
    assert_eq!(app.left.view.size, size_was);

    // A click after a Space applies the item clicked, as ever.
    app.open_menu_at(left);
    goto(&mut app, size(app::Side::Left));
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.left.view.size, !size_was);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let (row, _) = *app
        .menu_item_tiles
        .iter()
        .find(|&&(_, idx)| idx == app.menu_item)
        .unwrap();
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        row.x + 1,
        row.y,
    );
    assert!(!app.menu_open);
    assert_eq!(app.left.view.size, size_was);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Git's letters on rows deep in the tree: a nested change, and a file in
/// an untracked directory.
#[test]
fn nested_rows_in_the_tree_get_their_git_markers() {
    let (mut app, dir) = tree_app("git_markers");
    let mut status = git::parse_status(
        b"# branch.oid abc\0# branch.head main\0\
1 .M N... 1 1 1 a a src/app.rs\0? src/ui/\0",
    );
    status.root = dir.clone();
    app.left.git.set_view(&dir, status, "");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(selected_name(&app), "src/ui");
    press(&mut app, KeyCode::Right);
    let screen = tree_screen(&mut app);
    let row = |name: &str| {
        screen
            .iter()
            .find(|line| line.contains(name))
            .unwrap_or_else(|| panic!("{name}: {screen:#?}"))
            .clone()
    };
    // On 40 columns the long names are cut, the letters kept.
    assert!(row("app.rs ").contains("app.rs M"), "{screen:#?}");
    assert!(row("tes\u{2026}").contains("tes\u{2026} ?"), "{screen:#?}");
    assert!(row("\u{25be} ui").contains(" ?\u{2502}"), "{screen:#?}");
    assert!(row("\u{25be} src").contains(" M\u{2502}"), "{screen:#?}");
    assert!(row("Cargo.t").contains("\u{2026}  \u{2502}"), "{screen:#?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The pointer by what's under it, on a drawn screen: the hand on what
/// works like a button, the arrow on file rows and the rest, the divider's
/// shape on the divider (and anywhere while it's dragged), the text one on
/// the command line's typed text and the editor's.
#[test]
fn the_pointer_takes_the_shape_of_what_is_under_it() {
    let (mut app, dir) = app_on_a_file("pointer_shape", "x\n", false);
    app.column_headers = true;
    type_text(&mut app, "echo");
    draw_screen(&mut app);
    let at =
        |app: &App, rect: ratatui::layout::Rect| pointer_shape(app, Position::new(rect.x, rect.y));
    let hits = app.pane_hits(app::Side::Left).clone();
    assert!(!hits.headers.is_empty());
    for (rect, _) in &hits.headers {
        assert_eq!(at(&app, *rect), Pointer::Hand);
    }
    assert_eq!(at(&app, hits.title), Pointer::Hand);
    assert_eq!(at(&app, hits.rows), Pointer::Default);
    let (tile, _) = app.fn_key_tiles[0];
    assert_eq!(at(&app, tile), Pointer::Hand);
    let (bar, _) = app.menu_bar_tiles[0];
    assert_eq!(at(&app, bar), Pointer::Hand);
    assert_eq!(at(&app, app.split_handle), Pointer::ColResize);
    let (line, _) = app.command_line_hit.expect("typed text drawn");
    assert_eq!(at(&app, line), Pointer::Text);
    // Held, the divider keeps its shape wherever the mouse goes.
    app.split_drag = Some(0);
    assert_eq!(at(&app, hits.rows), Pointer::ColResize);
    app.split_drag = None;

    // A dialog: its buttons take the hand, nothing else anything.
    app.run_action(Action::Quit).unwrap();
    let terminal = draw_screen(&mut app);
    let (quit, _) = dialog_tile(&app, &terminal, DialogHit::Button(0));
    assert_eq!(at(&app, quit), Pointer::Hand);
    assert_eq!(at(&app, hits.title), Pointer::Default);
    assert_eq!(at(&app, tile), Pointer::Default);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_pointer_over_the_editor_is_the_text_one_and_its_path_a_hand() {
    let (mut app, dir) = app_on_a_file("pointer_editor", "hello\n", true);
    draw_screen(&mut app);
    let text = app.editor_text_area;
    assert_eq!(
        pointer_shape(&app, Position::new(text.x + 1, text.y + 1)),
        Pointer::Text
    );
    let title = app.editor_title;
    assert!(title.width > 0);
    assert_eq!(
        pointer_shape(&app, Position::new(title.x, title.y)),
        Pointer::Hand
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An open menu: its enabled items take the hand, the rest of the screen
/// (which a click only closes it from) the arrow.
#[test]
fn the_pointer_over_an_open_menu() {
    let (mut app, dir) = app_on_a_file("pointer_menu", "x\n", false);
    app.open_menu();
    draw_screen(&mut app);
    let items = app.menu_bar()[app.menu_category].items;
    let (enabled, _) = *app
        .menu_item_tiles
        .iter()
        .find(|&&(_, idx)| app.action_enabled(items[idx]))
        .expect("an enabled item");
    assert_eq!(
        pointer_shape(&app, Position::new(enabled.x, enabled.y)),
        Pointer::Hand
    );
    let (tile, _) = app.fn_key_tiles[0];
    assert_eq!(
        pointer_shape(&app, Position::new(tile.x, tile.y)),
        Pointer::Default
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pointer_names_are_the_css_ones() {
    assert_eq!(Pointer::Default.name(), "default");
    assert_eq!(Pointer::Hand.name(), "pointer");
    assert_eq!(Pointer::ColResize.name(), "ew-resize");
    assert_eq!(Pointer::Text.name(), "text");
}

/// A dialog's text field is typed into: the text pointer, like the editor;
/// its buttons take the hand.
#[test]
fn the_pointer_over_a_dialog_field_is_the_text_one() {
    let (mut app, dir) = app_on_a_file("pointer_field", "x\n", false);
    app.run_action(Action::MkDir).unwrap();
    draw_screen(&mut app);
    let shape_of = |app: &App, wanted: fn(&DialogHit) -> bool| {
        let (rect, _) = app
            .dialog_tiles
            .iter()
            .find(|(_, hit)| wanted(hit))
            .expect("a tile");
        pointer_shape(app, Position::new(rect.x, rect.y))
    };
    assert_eq!(
        shape_of(&app, |hit| matches!(hit, DialogHit::Field)),
        Pointer::Text
    );
    assert_eq!(
        shape_of(&app, |hit| matches!(hit, DialogHit::Button(_))),
        Pointer::Hand
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// AltGr types Polish letters; some terminals add Alt (or Ctrl+Alt) to the
/// letter it gives. None of those may open a menu by the Alt+letter of the
/// plain letter (AltGr+L is `ł`, not the Left menu): the letter is typed.
#[test]
fn altgr_polish_letters_are_typed_not_alt_shortcuts() {
    let altgr = [
        KeyModifiers::NONE,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL | KeyModifiers::ALT,
        KeyModifiers::SHIFT | KeyModifiers::ALT,
    ];
    for modifiers in altgr {
        // The command line.
        let (mut app, dir) = app_on_a_file("altgr_cmdline", "x", false);
        for c in ['ł', 'ą', 'ę', 'ś', 'Ł'] {
            handle_key(&mut app, KeyCode::Char(c), modifiers).unwrap();
        }
        assert!(!app.menu_open, "{modifiers:?}");
        assert_eq!(app.command_line.text(), "łąęśŁ", "{modifiers:?}");
        std::fs::remove_dir_all(&dir).unwrap();

        // The quick search.
        let (mut app, dir) = app_on_a_file("altgr_quick", "x", false);
        std::fs::write(dir.join("łódź.txt"), "").unwrap();
        app.left.reload().unwrap();
        app.run_action(Action::QuickSearch).unwrap();
        handle_key(&mut app, KeyCode::Char('ł'), modifiers).unwrap();
        handle_key(&mut app, KeyCode::Char('ó'), modifiers).unwrap();
        assert!(!app.menu_open, "{modifiers:?}");
        assert_eq!(app.quick_search.as_deref(), Some("łó"), "{modifiers:?}");
        std::fs::remove_dir_all(&dir).unwrap();

        // A dialog's field.
        let (mut app, dir) = app_on_a_file("altgr_dialog", "x", false);
        press(&mut app, KeyCode::F(7));
        handle_key(&mut app, KeyCode::Char('ż'), modifiers).unwrap();
        handle_key(&mut app, KeyCode::Char('ł'), modifiers).unwrap();
        assert_eq!(mkdir_field(&app), "żł", "{modifiers:?}");
        std::fs::remove_dir_all(&dir).unwrap();

        // The editor.
        let (mut app, dir) = app_on_a_file("altgr_editor", "", true);
        handle_key(&mut app, KeyCode::Char('ł'), modifiers).unwrap();
        handle_key(&mut app, KeyCode::Char('ń'), modifiers).unwrap();
        assert!(!app.menu_open, "{modifiers:?}");
        assert_eq!(
            app.editor.as_ref().unwrap().lines()[0],
            "łń",
            "{modifiers:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The plain Alt+letter still opens its menu.
    let (mut app, dir) = app_on_a_file("altgr_alt_l", "x", false);
    handle_key(&mut app, KeyCode::Char('l'), KeyModifiers::ALT).unwrap();
    assert!(app.menu_open);
    assert_eq!(app.menu_bar()[app.menu_category].title, "Left");
    assert!(app.command_line.text().is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The left pane of `app_on_a_long_list` in Brief with Two Columns, drawn;
/// says how many rows a column has.
fn two_columns(app: &mut App) -> usize {
    let left = app::Side::Left;
    app.run_action(Action::Pane(left, menu::PaneItem::Brief))
        .unwrap();
    assert!(app.action_enabled(Action::Pane(left, menu::PaneItem::TwoColumns)));
    app.run_action(Action::Pane(left, menu::PaneItem::TwoColumns))
        .unwrap();
    assert_eq!(
        app.menu_shortcut(Action::Pane(left, menu::PaneItem::TwoColumns)),
        Some("[x]")
    );
    draw_screen(app);
    app.pane_hits(left).column_rows().expect("two columns")
}

/// Where the last frame drew entry `idx` of the left pane in Two
/// Columns: a cell of its row, in the column it's in.
fn two_column_cell(app: &App, idx: usize) -> (u16, u16) {
    let hits = app.pane_hits(app::Side::Left);
    let split = hits.column_split.unwrap();
    if let Some(n) = hits.targets.iter().position(|&t| t == Some(idx)) {
        return (hits.rows.x + 1, hits.rows.y + n as u16);
    }
    let n = hits
        .second_targets
        .iter()
        .position(|&t| t == Some(idx))
        .unwrap_or_else(|| panic!("{idx} not shown"));
    (split + 2, hits.rows.y + n as u16)
}

/// Brief in Two Columns: the names down the first column and on down the
/// second, a line between them, a long name cut with `…`; Full and the
/// tree keep one column, and the switch is greyed there.
#[test]
fn two_columns_lay_brief_out_down_the_first_column_then_the_second() {
    let (mut app, dir) = app_on_a_long_list("two_columns_layout");
    let long = "a_name_much_longer_than_a_column_is_wide.txt";
    std::fs::write(dir.join(long), "").unwrap();
    app.left.reload().unwrap();
    let left = app::Side::Left;
    let two = Action::Pane(left, menu::PaneItem::TwoColumns);
    // Greyed in Full, and nothing changes there.
    assert!(!app.action_enabled(two));
    draw_screen(&mut app);
    assert_eq!(app.pane_hits(left).column_split, None);

    let rows = two_columns(&mut app);
    let terminal = draw_screen(&mut app);
    let hits = app.pane_hits(left).clone();
    let split = hits.column_split.unwrap();
    assert_eq!(hits.targets[0], Some(0));
    assert_eq!(hits.second_targets[0], Some(rows));
    assert_eq!(hits.wheel_step, rows);
    // A Name header over each column, either one sorting.
    assert_eq!(hits.headers.len(), 2);
    assert!(hits.headers[1].0.x > split);
    assert!(
        hits.headers
            .iter()
            .all(|&(_, key)| key == pane::SortKey::Name)
    );
    let buf = terminal.backend().buffer();
    let row_text = |y: u16, from: u16, to: u16| -> String {
        (from..to)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    };
    for y in hits.rows.y..hits.rows.bottom() {
        assert_eq!(buf[(split, y)].symbol(), "│");
    }
    let second = &app.left.entries[rows].name;
    assert!(row_text(hits.rows.y, split + 1, hits.rows.right()).starts_with(second.as_str()));
    let first = row_text(hits.rows.y, hits.rows.x, split);
    assert!(first.starts_with(".."), "{first}");
    // The long name, cut to its column.
    let idx = entry_index(&app.left, long);
    let (x, y) = two_column_cell(&app, idx);
    let (from, to) = if x > split {
        (split + 1, hits.rows.right())
    } else {
        (hits.rows.x, split)
    };
    let text = row_text(y, from, to);
    assert!(text.starts_with("a_name_much"), "{text}");
    assert!(text.trim_end().ends_with('…'), "{text}");
    assert_eq!(text.chars().count(), usize::from(to - from));

    // The tree keeps one column, and greys the switch.
    app.run_action(Action::Pane(left, menu::PaneItem::Tree))
        .unwrap();
    draw_screen(&mut app);
    assert_eq!(app.pane_hits(left).column_split, None);
    assert!(!app.action_enabled(two));
    app.run_action(Action::Pane(left, menu::PaneItem::Tree))
        .unwrap();
    draw_screen(&mut app);
    assert!(app.pane_hits(left).column_split.is_some());
    // So does Full, the switch kept for Brief.
    app.run_action(Action::Pane(left, menu::PaneItem::Full))
        .unwrap();
    draw_screen(&mut app);
    assert_eq!(app.pane_hits(left).column_split, None);
    assert!(app.left.view.two_columns);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// In Two Columns ↑/↓ go through the list in order, from the bottom of
/// one column to the top of the next; ←/→ to the same row of the column
/// beside (the end of the list if it's shorter); PgUp/PgDn a page of both
/// columns; the list scrolls a column at a time.
#[test]
fn two_columns_keys_move_down_the_columns_and_across_them() {
    let (mut app, dir) = app_on_a_long_list("two_columns_keys");
    let left = app::Side::Left;
    let rows = two_columns(&mut app);
    let count = app.left.entries.len();
    assert!(count > 2 * rows, "a list longer than both columns");
    press(&mut app, KeyCode::Home);
    for _ in 0..rows {
        press(&mut app, KeyCode::Down);
    }
    draw_screen(&mut app);
    assert_eq!(app.left.selected, rows);
    assert_eq!(app.pane_hits(left).second_targets[0], Some(rows));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.left.selected, rows - 1);
    // Across: the same row of the next column, and back.
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.left.selected, 1 + rows);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.left.selected, 1);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.left.selected, 0);
    // Into the third column: the view moves on by one column.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    draw_screen(&mut app);
    let expected = (1 + 2 * rows).min(count - 1);
    assert_eq!(app.left.selected, expected);
    assert_eq!(app.pane_hits(left).offset, rows);
    assert_eq!(app.pane_hits(left).second_targets[0], Some(2 * rows));
    // Past the end: the last entry.
    press(&mut app, KeyCode::Right);
    assert_eq!(app.left.selected, count - 1);
    // A page is both columns.
    press(&mut app, KeyCode::Home);
    draw_screen(&mut app);
    assert_eq!(app.pane_hits(left).offset, 0);
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.left.selected, 2 * rows);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(app.left.selected, 0);
    // End: the last column at the right, a whole column's step from the top.
    press(&mut app, KeyCode::End);
    draw_screen(&mut app);
    let hits = app.pane_hits(left);
    assert_eq!(hits.offset % rows, 0);
    assert_eq!(hits.offset, hits.max_offset);
    assert_eq!(hits.max_offset, (count.div_ceil(rows) - 2) * rows);
    assert!(shows_two(&app, count - 1));
    // The command line's own ←/→ while something's typed there.
    typed(&mut app, "ab");
    let before = app.left.selected;
    press(&mut app, KeyCode::Left);
    assert_eq!(app.left.selected, before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Whether the last frame shows entry `idx` of the left pane, in either
/// column.
fn shows_two(app: &App, idx: usize) -> bool {
    let hits = app.pane_hits(app::Side::Left);
    hits.targets.contains(&Some(idx)) || hits.second_targets.contains(&Some(idx))
}

/// The mouse in Two Columns: a click, a double click, a right click and
/// the wheel go by the column the pointer is in; the line between them
/// is no row.
#[test]
fn two_columns_clicks_and_the_wheel_go_by_the_column() {
    let (mut app, dir) = app_on_a_long_list("two_columns_mouse");
    let left = app::Side::Left;
    let rows = two_columns(&mut app);
    press(&mut app, KeyCode::Home);
    draw_screen(&mut app);
    // A file in the second column.
    let idx = rows + 2;
    let (x, y) = two_column_cell(&app, idx);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Right), x, y);
    assert!(app.left.marked.contains(&app.left.entries[idx].name));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    assert_eq!(app.left.selected, idx);
    // The same row of the first column.
    let (x1, _) = two_column_cell(&app, 2);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x1, y);
    assert_eq!(app.left.selected, 2);
    // The line between: nothing.
    let split = app.pane_hits(left).column_split.unwrap();
    app.last_click = None;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), split, y);
    assert_eq!(app.left.selected, 2);
    // The wheel: a column a notch, to the end and back.
    let (offset, max) = wheel_pane(&mut app, left, true);
    assert_eq!(offset, rows.min(max));
    let (offset, _) = wheel_pane(&mut app, left, true);
    assert_eq!(offset, max);
    // A click after the wheel picks the entry shown there.
    let idx = app.pane_hits(left).second_targets[0].unwrap();
    let (x, y) = two_column_cell(&app, idx);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    assert_eq!(app.left.selected, idx);
    assert_eq!(
        wheel_pane(&mut app, left, false).0,
        max.saturating_sub(rows)
    );
    // A double click on a file shown in the second column edits it.
    press(&mut app, KeyCode::Home);
    draw_screen(&mut app);
    let idx = app.pane_hits(left).second_targets[1].unwrap();
    let name = app.left.entries[idx].name.clone();
    let (x, y) = two_column_cell(&app, idx);
    app.last_click = None;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    let editor = app.editor.as_ref().expect("editing");
    assert!(editor.path.ends_with(&name));
    std::fs::remove_dir_all(&dir).unwrap();
}

fn mouse_with(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16), mods: KeyModifiers) {
    let event = MouseEvent {
        kind,
        column,
        row,
        modifiers: mods,
    };
    handle_mouse(app, event).unwrap();
}

/// Where the last frame drew `c` on row `y` of the quick view's text.
fn preview_cell_of(
    terminal: &ratatui::Terminal<ratatui::backend::TestBackend>,
    app: &App,
    y: u16,
    c: &str,
) -> (u16, u16) {
    let area = app.preview_text_area;
    let buf = terminal.backend().buffer();
    let x = (area.x..area.right())
        .find(|&x| buf[(x, area.y + y)].symbol() == c)
        .unwrap_or_else(|| panic!("{c} not on row {y}"));
    (x, area.y + y)
}

/// A drag in the quick view's text selects from the press to the
/// pointer, in the text's own places: past the line numbers, through a
/// tab, along wrapped rows; the numbers and the drag past the edge never
/// add anything of their own. The selection is drawn as the editor's.
#[test]
fn a_drag_in_the_quick_view_selects_text_past_numbers_tabs_and_wrapping() {
    let long: String = (0..60).map(|n| char::from(b'a' + (n % 26) as u8)).collect();
    let text = format!("alpha beta\n\tTab here\n{long}\nlast\n");
    let (mut app, dir) = previewing("preview_drag", &text);
    app.line_numbers = true;
    let terminal = draw_screen(&mut app);
    let area = app.preview_text_area;
    assert!(area.width > 0 && area.height > 0);
    assert!(app.preview_gutter > 0);
    let left = app.right_pane_area;
    assert!(area.x > left.x + 1, "right of the numbers");
    // Press on `beta`'s b, drag to the tab line's `T`.
    let b = preview_cell_of(&terminal, &app, 0, "b");
    let t = preview_cell_of(&terminal, &app, 1, "T");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), b.0, b.1);
    assert!(app.preview_focus);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), t.0, t.1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), t.0, t.1);
    assert_eq!(
        preview_selection(&app),
        Some((editor::Pos::new(0, 6), editor::Pos::new(1, 1)))
    );
    // Drawn in the editor's selection colours.
    let terminal = draw_screen(&mut app);
    let buf = terminal.backend().buffer();
    assert_eq!(buf[b].bg, ui::SELECTION_BG);
    assert_ne!(buf[(area.x, area.y)].bg, ui::SELECTION_BG);
    // A drag on over the numbers stops at the text's left edge.
    app.preview_last_click = None;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), b.0, b.1);
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        area.x - 2,
        b.1 + 1,
    );
    assert_eq!(
        preview_selection(&app),
        Some((editor::Pos::new(0, 6), editor::Pos::new(1, 0)))
    );
    // A press on the numbers selects nothing, nor does a drag from there.
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        area.x - 2,
        b.1 + 1,
    );
    let before = preview_selection(&app);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.x - 2,
        b.1,
    );
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), t.0, t.1);
    assert_eq!(preview_selection(&app), before);

    // Wrapped: the long line's second row goes on from where the first
    // stopped.
    app.wrap_lines = true;
    let terminal = draw_screen(&mut app);
    let area = app.preview_text_area;
    let wrap = editor::wrap_width_for(usize::from(area.width));
    let starts = editor::LineLayout::new(&long, Some(wrap)).starts;
    assert!(starts.len() > 1, "the long line wraps");
    let buf = terminal.backend().buffer();
    // Rows: alpha, the tab line, then the long line's.
    let second_row = area.y + 3;
    let first_char = buf[(area.x, second_row)].symbol().to_string();
    assert_eq!(first_char, long[starts[1]..starts[1] + 1]);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.x,
        area.y + 2,
    );
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        area.x + 3,
        second_row,
    );
    assert_eq!(
        preview_selection(&app),
        Some((editor::Pos::new(2, 0), editor::Pos::new(2, starts[1] + 3)))
    );
    // Below the text: up to its end.
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        area.x + 3,
        area.bottom() - 1,
    );
    assert_eq!(
        preview_selection(&app).map(|(_, end)| end),
        Some(editor::Pos::new(3, 4))
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Ctrl+A, Ctrl+C in the quick view copies what the editor would: the last
/// line break only if the file has one, and never for a big file's start
/// (what's past the read limit isn't the file's end).
#[test]
fn the_quick_view_copies_the_last_line_break_as_the_editor_does() {
    let copy_all = |name: &str, text: &str| {
        let (mut app, dir) = previewing(name, text);
        ctrl(&mut app, 'a');
        ctrl(&mut app, 'c');
        let copied = app.clipboard.paste();
        let flash = app.flash.as_ref().unwrap().0.clone();
        std::fs::remove_dir_all(&dir).unwrap();
        (copied, flash)
    };
    assert_eq!(
        copy_all("preview_nl_one", "one\n"),
        ("one\n".to_string(), "Copied 1 line".to_string())
    );
    assert_eq!(
        copy_all("preview_nl_none", "one\ntwo"),
        ("one\ntwo".to_string(), "Copied 2 lines".to_string())
    );
    assert_eq!(
        copy_all("preview_nl_crlf", "one\r\ntwo\r\n").0,
        "one\ntwo\n"
    );
    // Eight bytes a line: the read limit ends right after a line break,
    // which isn't the file's end.
    assert_eq!(preview::PREVIEW_READ_LIMIT % 8, 0);
    let big = "1234567\n".repeat(preview::PREVIEW_READ_LIMIT / 8 + 10);
    let (copied, _) = copy_all("preview_nl_big", &big);
    assert_eq!(copied.len(), preview::PREVIEW_READ_LIMIT - 1);
    assert!(!copied.ends_with('\n'), "a cut text has no end of its own");
    // Not to the end: as it is.
    let (mut app, dir) = previewing("preview_nl_part", "one\ntwo\n");
    ctrl(&mut app, 'a');
    let find = app.preview_find.as_mut().unwrap();
    find.text.select_to(editor::Pos::new(1, 2), true);
    ctrl(&mut app, 'c');
    assert_eq!(app.clipboard.paste(), "one\ntw");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A double click selects a word, Shift+click stretches the selection, a
/// plain click and Esc let go of it, Ctrl+A takes all the text; Ctrl+C
/// copies it as the editor does, with a flash saying how much. F3 stays
/// Hex/Text with a selection made by hand.
#[test]
fn the_quick_view_selects_words_and_all_and_copies_with_a_flash() {
    let (mut app, dir) = previewing("preview_copy", "alpha beta_gamma, delta\nsecond line\n");
    let terminal = draw_screen(&mut app);
    // Nothing selected yet.
    ctrl(&mut app, 'c');
    assert_eq!(app.flash.as_ref().unwrap().0, "Nothing selected");
    assert_eq!(app.clipboard.paste(), "");
    let g = preview_cell_of(&terminal, &app, 0, "g");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), g.0, g.1);
    assert_eq!(preview_selection(&app), None, "a click selects nothing");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), g.0, g.1);
    assert_eq!(
        preview_selection(&app),
        Some((editor::Pos::new(0, 6), editor::Pos::new(0, 16)))
    );
    ctrl(&mut app, 'c');
    assert_eq!(app.clipboard.paste(), "beta_gamma");
    assert_eq!(app.flash.as_ref().unwrap().0, "Copied 10 chars");
    assert!(!app.preview_f3_finds_next());
    // Shift+click on the second line stretches it there.
    let s = preview_cell_of(&terminal, &app, 1, "s");
    mouse_with(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        (s.0 + 3, s.1),
        KeyModifiers::SHIFT,
    );
    assert_eq!(
        preview_selection(&app),
        Some((editor::Pos::new(0, 6), editor::Pos::new(1, 3)))
    );
    ctrl(&mut app, 'c');
    assert_eq!(app.clipboard.paste(), "beta_gamma, delta\nsec");
    assert_eq!(app.flash.as_ref().unwrap().0, "Copied 2 lines");
    // Kept while scrolling; Esc lets go of it, the quick view staying.
    press(&mut app, KeyCode::Down);
    assert!(preview_selection(&app).is_some());
    press(&mut app, KeyCode::Esc);
    assert_eq!(preview_selection(&app), None);
    assert!(app.quick_view);
    // Ctrl+A: all of it, the last line break too, as the editor copies it.
    ctrl(&mut app, 'a');
    ctrl(&mut app, 'c');
    assert_eq!(
        app.clipboard.paste(),
        "alpha beta_gamma, delta\nsecond line\n"
    );
    assert_eq!(app.flash.as_ref().unwrap().0, "Copied 2 lines");
    assert_eq!(app.command_line.text(), "", "nothing typed");
    // After a search F3 is Find Next while its match is selected; a
    // selection made by hand leaves F3 as Hex.
    ctrl(&mut app, 'f');
    typed(&mut app, "delta");
    press(&mut app, KeyCode::Enter);
    assert!(app.preview_f3_finds_next());
    ctrl(&mut app, 'a');
    assert!(!app.preview_f3_finds_next());
    press(&mut app, KeyCode::F(3));
    assert!(app.preview_shows_hex());
    // A plain click lets go of a selection.
    press(&mut app, KeyCode::F(3));
    draw_screen(&mut app);
    ctrl(&mut app, 'a');
    assert!(preview_selection(&app).is_some());
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), g.0, g.1);
    assert_eq!(preview_selection(&app), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The editor's Ctrl+C says how much it copied, as the quick view's does.
#[test]
fn the_editors_copy_flashes_how_much() {
    let (mut app, dir) = app_on_a_file("editor_copy_flash", "abcdef\nsecond\n", true);
    for _ in 0..3 {
        handle_key(&mut app, KeyCode::Right, KeyModifiers::SHIFT).unwrap();
    }
    ctrl(&mut app, 'c');
    assert_eq!(app.clipboard.paste(), "abc");
    assert_eq!(app.flash.as_ref().unwrap().0, "Copied 3 chars");
    handle_key(&mut app, KeyCode::Down, KeyModifiers::SHIFT).unwrap();
    ctrl(&mut app, 'c');
    assert_eq!(app.flash.as_ref().unwrap().0, "Copied 2 lines");
    std::fs::remove_dir_all(&dir).unwrap();
}
