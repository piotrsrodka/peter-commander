use super::*;
use crate::pane::PaneView;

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
    let (mut app, dir) = app_with_files("editor_rename_taken", &[("a.txt", b"a"), ("b.txt", b"b")]);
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

    app.open_menu_at(1);
    std::fs::write(dir.join("c.txt"), "c").unwrap();
    touch(&dir, 20);
    app.refresh_from_disk();
    assert!(app.left.entries.iter().any(|e| e.name == "c.txt"));
    assert!(app.menu_open && app.menu_category == 1);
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
    let (mut app, dir) = app_with_files("edit_refused", &[("a.txt", b"x"), ("bin.dat", b"\0\x01")]);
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
    app.command_line = crate::transfer::TextField::new("ls".to_string());
    app.escape();
    assert!(
        app.preview_find
            .as_ref()
            .unwrap()
            .text
            .selection()
            .is_none()
    );
    assert_eq!(app.command_line.text(), "ls");
    app.escape();
    assert_eq!(app.command_line.text(), "");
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
    let dir = std::env::temp_dir().join(format!("pc_test_job_pane_gone_{}", std::process::id()));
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
        Some("data.json.xz is a single compressed file: F3 views it, File > Decompress unpacks it")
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
        app.command_line = crate::transfer::TextField::new(format!("cd {to}"));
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
    let names =
        |app: &App| -> Vec<String> { app.left.entries.iter().map(|e| e.name.clone()).collect() };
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
        Action::Pane(Side::Left, PaneItem::Sort(SortKey::Size)),
        Action::Pane(Side::Left, PaneItem::Brief),
        Action::Pane(Side::Left, PaneItem::Reread),
        Action::SelectFiles,
    ] {
        assert!(!app.action_enabled(action), "{action:?}");
    }
    // The Right menu's pane lists its files as ever.
    assert!(app.action_enabled(Action::Pane(Side::Right, PaneItem::Reread)));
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
    let request =
        |app: &App| preview::diff_request(&app.left).map(|request| (request.kind, request.path));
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

fn selected_change(app: &App) -> (crate::git_diff::Group, String) {
    let row = app.left.selected_change().unwrap();
    (row.group, row.path.clone())
}

/// F2 keeps the cursor in the group the file was in, on the next file
/// there (the one before, after the last), both ways; only a group left
/// empty has it follow the file.
#[test]
fn f2_keeps_the_cursor_in_its_group() {
    use crate::git_diff::Group::{Changes, Staged};
    let files = [
        ("a.txt", "a\n"),
        ("b.txt", "b\n"),
        ("c.txt", "c\n"),
        ("d.txt", "d\n"),
    ];
    let Some((mut app, base)) = real_repo("pc_test_git_stage_stay", &files) else {
        return;
    };
    for (path, _) in files {
        std::fs::write(base.join(path), "changed\n").unwrap();
    }
    rows_now(&mut app, &base);
    select_change(&mut app, Changes, "a.txt");
    // Staged one after another, the cursor never moved by hand.
    app.run_action(Action::Rename).unwrap();
    assert_eq!(selected_change(&app), (Changes, "b.txt".into()), "at once");
    rows_now(&mut app, &base);
    assert_eq!(selected_change(&app), (Changes, "b.txt".into()));
    app.run_action(Action::Rename).unwrap();
    // Twice before git's status comes: still down the group.
    app.run_action(Action::Rename).unwrap();
    assert_eq!(
        rows_now(&mut app, &base),
        [
            "Staged M a.txt",
            "Staged M b.txt",
            "Staged M c.txt",
            "Changes M d.txt"
        ]
    );
    assert_eq!(selected_change(&app), (Changes, "d.txt".into()));

    // Unstaged from Staged: the cursor stays in Staged.
    select_change(&mut app, Staged, "b.txt");
    app.run_action(Action::Rename).unwrap();
    rows_now(&mut app, &base);
    assert_eq!(selected_change(&app), (Staged, "c.txt".into()));
    // The last of its group: onto the one before.
    app.run_action(Action::Rename).unwrap();
    assert_eq!(
        rows_now(&mut app, &base),
        [
            "Staged M a.txt",
            "Changes M b.txt",
            "Changes M c.txt",
            "Changes M d.txt"
        ]
    );
    assert_eq!(selected_change(&app), (Staged, "a.txt".into()));
    // The group left empty: the file is followed.
    app.run_action(Action::Rename).unwrap();
    rows_now(&mut app, &base);
    assert_eq!(selected_change(&app), (Changes, "a.txt".into()));

    // A conflict staged after its confirmation: the same.
    std::fs::write(
        base.join("b.txt"),
        "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> x\n",
    )
    .unwrap();
    rows_now(&mut app, &base);
    select_change(&mut app, Changes, "b.txt");
    let changes = app.left.changes.as_mut().unwrap();
    changes.rows[changes.selected].letter = 'U';
    app.run_action(Action::Rename).unwrap();
    app.confirm_dialog().unwrap();
    rows_now(&mut app, &base);
    assert_eq!(selected_change(&app), (Changes, "c.txt".into()));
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
    let Some((mut app, base)) = real_repo("pc_test_git_untracked", &[("a.txt", "one\n")]) else {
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
    let Some((mut app, base)) = real_repo("pc_test_git_menu_labels", &[("a.txt", "one\n")]) else {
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

/// In the preset's group every Full value is on the left, as Full info
/// itself is: the group's switches line up under it.
#[test]
fn the_info_presets_full_values_are_all_on_the_left() {
    assert_eq!(SettingItem::InfoPreset.sides()[0], ("Full info", true));
    for (item, full) in INFO_PRESET_GROUP {
        assert_eq!(item.sides()[0].1, full, "{item:?}");
    }
    // Listed right under the preset, in the group's order, and nowhere
    // else.
    for (n, (item, _)) in INFO_PRESET_GROUP.iter().enumerate() {
        assert_eq!(SettingItem::ALL[1 + n], *item);
        assert_eq!(SettingItem::ALL.iter().filter(|i| *i == item).count(), 1);
    }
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
    assert_eq!(
        group(&app),
        [false, false, false, false, false, true, true, true]
    );
    assert_eq!(app.info_preset(), Some(false));
    assert!(app.left.readable_diff, "the view follows");
    assert!(app.setting_disabled(SettingItem::ShadedGutter), "greyed");
    app.settings_select_left();
    assert_eq!(
        group(&app),
        [true, true, true, true, true, false, false, false]
    );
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
        "full_path_prompt=false",
        "git_status=false",
        "line_numbers=false",
        "readable_diffs=true",
        "hide_hidden_files=true",
        "editor_focus_mode=true",
    ] {
        assert!(saved.lines().any(|l| l == line), "{line}\n{saved}");
    }
    assert!(!saved.contains("info_preset"), "{saved}");
    let again = App::new().unwrap();
    assert!(!again.column_headers && !again.pane_totals && again.readable_diffs);
    assert!(!again.full_path_prompt);
    assert!(again.left.hide_hidden && again.editor_focus_mode);

    // Esc puts the group back as it was when the dialog opened.
    app.run_action(Action::Settings).unwrap();
    app.settings_select_left();
    assert_eq!(app.info_preset(), Some(true));
    app.settings_cancel();
    assert_eq!(
        group(&app),
        [false, false, false, false, false, true, true, true]
    );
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

/// Swapping a switch's sides moves only its labels: a settings file
/// saved before reads the same, and the side picked writes the same key.
#[test]
fn swapped_setting_sides_keep_the_saved_settings() {
    let config = own_settings_dir("swapped_sides");
    let swapped = [
        SettingItem::ReadableDiffs,
        SettingItem::ClassicStyle,
        SettingItem::ShadedGutter,
        SettingItem::InternalPreview,
        SettingItem::MouseCapture,
        SettingItem::UseTrash,
        SettingItem::WaitAfterShellCommand,
    ];
    let saved: String = swapped
        .iter()
        .map(|item| format!("{}=false\n", item.key()))
        .collect();
    std::fs::write(config.join("settings"), saved).unwrap();
    let mut app = App::new().unwrap();
    app.line_numbers = true;
    for item in swapped {
        assert!(!app.setting_value(item), "{item:?} read as saved");
        app.run_action(Action::Settings).unwrap();
        if let Dialog::Settings { selected, .. } = &mut app.dialog {
            *selected = SettingItem::ALL.iter().position(|i| *i == item).unwrap();
        }
        // The side for `true`, wherever it is now.
        if item.sides()[0].1 {
            app.settings_select_left();
        } else {
            app.settings_select_right();
        }
        assert!(app.setting_value(item), "{item:?}");
        app.settings_save();
        let saved = std::fs::read_to_string(config.join("settings")).unwrap();
        assert!(saved.contains(&format!("{}=true", item.key())), "{saved}");
    }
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
    let changes = app.left.changes.as_mut().unwrap();
    changes.selected = changes.rows.len();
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

    // On a commit F2 and F8 have no file to work on: dimmed.
    let changes = app.left.changes.as_mut().unwrap();
    changes.selected = changes.rows.len();
    for action in [Action::Rename, Action::Delete, Action::DeletePermanently] {
        assert!(app.ruled_out(action).is_some(), "{action:?}");
    }
    assert!(app.ruled_out(Action::View).is_none());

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

/// A real repo with a changed text file, a changed binary one, a deleted
/// one and an unchanged one; the quick view open with its keyboard, on the
/// listing (the Changes view closed). `None` without git.
fn cycle_repo(name: &str) -> Option<(App, PathBuf)> {
    let (mut app, base) = real_repo(
        name,
        &[
            ("a.txt", "one\ntwo\n"),
            ("b.bin", "\0\u{1}\u{2}"),
            ("gone.txt", "x\n"),
            ("same.txt", "same\n"),
        ],
    )?;
    std::fs::write(base.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    std::fs::write(base.join("b.bin"), b"\0\x03\x04\x05").unwrap();
    std::fs::remove_file(base.join("gone.txt")).unwrap();
    git_refresh(&mut app, &base);
    app.left.close_changes();
    app.left.reload().unwrap();
    app.quick_view = true;
    app.preview_focus = true;
    app.preview_visible_width = 38;
    app.preview_visible_lines = 10;
    Some((app, base))
}

/// What the quick view shows: "Diff", "Text" or "Hex".
fn shown_view(app: &App) -> &'static str {
    if app.preview_shows_hex() {
        "Hex"
    } else if preview::diff_request(app.active_pane_ref()).is_some() {
        "Diff"
    } else {
        "Text"
    }
}

/// F3 with the quick view's keyboard, and what it shows then.
fn press_f3(app: &mut App) -> &'static str {
    assert!(app.press_preview_fn_key(Some(Action::View)));
    shown_view(app)
}

/// F4 from the quick view edits the work-tree file whatever it shows;
/// closing the editor brings the quick view back as it was.
fn assert_f4_edits(app: &mut App, file: &Path) {
    let before = shown_view(app);
    app.run_action(Action::Edit).unwrap();
    let editor = app.editor.as_ref().expect("the editor");
    assert!(crate::fs_ops::is_same_path(&editor.path, file), "{before}");
    app.run_action(Action::Close).unwrap();
    assert!(app.editor.is_none() && app.quick_view);
    app.preview_focus = true;
    assert_eq!(shown_view(app), before, "the view kept");
}

#[test]
fn f3_goes_round_diff_text_and_hex_for_a_changed_text_file() {
    let Some((mut app, base)) = cycle_repo("pc_test_f3_cycle") else {
        return;
    };
    app.line_numbers = true;
    select(&mut app, "a.txt");
    app.sync_preview_scroll();
    // Opens as its diff; F3 names the next view.
    assert_eq!(shown_view(&app), "Diff");
    assert!(app.preview_cycles_diff());
    assert_eq!(preview_tile(&app, "F3"), Some(("Text", true)));
    assert_eq!(preview_tile(&app, "F5"), None);
    assert!(matches!(
        settled_preview(&app),
        preview::PreviewContent::Diff(_)
    ));
    assert!(app.toggle_diff_view(), "Ctrl+D in the diff");
    assert!(app.preview_line_gutter(38) > 0, "the diff's numbers");
    assert!(!app.open_preview_find(), "no find in a diff");
    assert_eq!(app.menu_shortcut(Action::HexView), Some("[ ]"));
    assert!(app.action_enabled(Action::HexView));
    assert_f4_edits(&mut app, &base.join("a.txt"));

    // Text: the file as it is now, numbered, found in, gone to.
    app.preview_scroll = 3;
    assert_eq!(press_f3(&mut app), "Text");
    assert_eq!(app.preview_scroll, 0, "from its top");
    assert_eq!(preview_tile(&app, "F3"), Some(("Hex", true)));
    match settled_preview(&app) {
        preview::PreviewContent::Text(text) => {
            assert_eq!(*text.lines, ["one", "TWO", "three"]);
            assert_eq!(text.stats.lines, 3, "for the status bar");
        }
        _ => panic!("not the text"),
    }
    assert!(!app.toggle_diff_view(), "no Ctrl+D outside the diff");
    assert!(app.preview_line_gutter(38) > 0);
    assert!(app.open_preview_find());
    app.preview_find = None;
    assert!(app.request_goto_line());
    assert!(matches!(
        app.dialog,
        Dialog::TextInput {
            kind: TextInputKind::GotoLine,
            ..
        }
    ));
    app.dialog = Dialog::None;
    assert_eq!(app.menu_shortcut(Action::HexView), Some("[ ]"));
    assert_eq!(
        app.active_pane_ref().preview_title(),
        base.join("a.txt"),
        "the title (copied with the mouse) is the file's"
    );
    assert_f4_edits(&mut app, &base.join("a.txt"));

    // Hex: its bytes, F5 Goto, Ctrl+G an offset.
    assert_eq!(press_f3(&mut app), "Hex");
    assert_eq!(preview_tile(&app, "F3"), Some(("Diff", true)));
    assert_eq!(preview_tile(&app, "F5"), Some(("Goto", true)));
    let data = preview::hex_source(app.active_pane_ref()).unwrap();
    assert_eq!(&data.bytes(0, 4).unwrap()[..], b"one\n");
    assert_eq!(app.preview_line_gutter(38), 0);
    assert_eq!(app.menu_shortcut(Action::HexView), Some("[x]"));
    assert!(app.request_goto_line());
    assert!(matches!(
        app.dialog,
        Dialog::TextInput {
            kind: TextInputKind::Goto,
            ..
        }
    ));
    app.dialog = Dialog::None;
    assert_f4_edits(&mut app, &base.join("a.txt"));

    // And round to the diff.
    assert_eq!(press_f3(&mut app), "Diff");
    assert_eq!(preview_tile(&app, "F3"), Some(("Text", true)));

    // Options > Hex View: hex, and off back to the diff it opens as.
    app.run_action(Action::HexView).unwrap();
    assert_eq!(shown_view(&app), "Hex");
    app.run_action(Action::HexView).unwrap();
    assert_eq!(shown_view(&app), "Diff");

    // Another file starts as it comes: the changed one back as its diff.
    press_f3(&mut app);
    select(&mut app, "same.txt");
    app.sync_preview_scroll();
    assert_eq!(shown_view(&app), "Text");
    select(&mut app, "a.txt");
    app.sync_preview_scroll();
    assert_eq!(shown_view(&app), "Diff");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn an_unchanged_file_still_switches_only_between_text_and_hex() {
    let Some((mut app, base)) = cycle_repo("pc_test_f3_unchanged") else {
        return;
    };
    select(&mut app, "same.txt");
    app.sync_preview_scroll();
    assert!(!app.preview_cycles_diff());
    assert_eq!(shown_view(&app), "Text");
    assert_eq!(preview_tile(&app, "F3"), Some(("Hex", true)));
    assert_eq!(press_f3(&mut app), "Hex");
    assert_eq!(preview_tile(&app, "F3"), Some(("Text", true)));
    assert_eq!(press_f3(&mut app), "Text");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_changed_binary_file_shows_as_binary_and_says_it_is_modified() {
    let Some((mut app, base)) = cycle_repo("pc_test_f3_binary") else {
        return;
    };
    select(&mut app, "b.bin");
    app.sync_preview_scroll();
    assert!(!app.preview_cycles_diff(), "no diff in the cycle");
    assert!(preview::diff_request(&app.left).is_none());
    assert!(
        preview::change_request(&app.left).is_some(),
        "changed all the same"
    );
    assert!(app.preview_shows_hex(), "hex, as any binary file");
    assert_eq!(
        preview::changed_binary_note(&app.left),
        Some("modified (binary)")
    );
    assert_eq!(preview_tile(&app, "F3"), Some(("Text", false)), "dimmed");
    assert!(app.press_preview_fn_key(Some(Action::View)), "taken, idle");
    assert!(app.preview_shows_hex());
    assert!(!app.action_enabled(Action::HexView));
    // An unchanged file says nothing of the kind.
    select(&mut app, "same.txt");
    assert_eq!(preview::changed_binary_note(&app.left), None);
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn f3_goes_round_the_views_in_the_changes_view_too() {
    use crate::git_diff::Group;
    let Some((mut app, base)) = cycle_repo("pc_test_f3_cycle_changes") else {
        return;
    };
    app.run_action(Action::GitChanges).unwrap();
    git_refresh(&mut app, &base);
    app.quick_view = true;
    app.preview_focus = true;

    // A changed text file: Diff, Text, Hex, Diff.
    select_change(&mut app, Group::Changes, "a.txt");
    app.sync_preview_scroll();
    assert_eq!(shown_view(&app), "Diff");
    assert!(matches!(
        settled_preview(&app),
        preview::PreviewContent::Diff(_)
    ));
    assert_eq!(preview_tile(&app, "F3"), Some(("Text", true)));
    assert_f4_edits(&mut app, &base.join("a.txt"));
    assert_eq!(press_f3(&mut app), "Text");
    assert!(matches!(
        settled_preview(&app),
        preview::PreviewContent::Text(text) if *text.lines == ["one", "TWO", "three"]
    ));
    assert_eq!(preview::syntax_name(&app.left).as_deref(), Some("a.txt"));
    assert!(app.open_preview_find(), "find in the file's text");
    app.preview_find = None;
    assert_f4_edits(&mut app, &base.join("a.txt"));
    assert_eq!(press_f3(&mut app), "Hex");
    let data = preview::hex_source(app.active_pane_ref()).unwrap();
    assert_eq!(&data.bytes(0, 4).unwrap()[..], b"one\n");
    assert_f4_edits(&mut app, &base.join("a.txt"));
    assert_eq!(press_f3(&mut app), "Diff");

    // Moving on: the next row starts as its diff again.
    press_f3(&mut app);
    select_change(&mut app, Group::Changes, "gone.txt");
    app.sync_preview_scroll();
    // A deleted file: only its diff, F3 dimmed.
    assert_eq!(shown_view(&app), "Diff");
    assert!(!app.preview_cycles_diff());
    assert_eq!(preview_tile(&app, "F3"), Some(("Hex", false)));
    assert!(app.press_preview_fn_key(Some(Action::View)), "taken, idle");
    assert_eq!(shown_view(&app), "Diff");
    assert!(!app.action_enabled(Action::HexView));

    // A changed binary file: as binaries show, said to be modified.
    select_change(&mut app, Group::Changes, "b.bin");
    app.sync_preview_scroll();
    assert!(app.preview_shows_hex());
    assert_eq!(
        preview::changed_binary_note(&app.left),
        Some("modified (binary)")
    );
    assert_eq!(preview_tile(&app, "F3"), Some(("Text", false)));
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_deletion_row_stays_its_diff_with_the_file_back_untracked() {
    use crate::git_diff::Group;
    // `same.txt` there: deleted in the index, and on disk again, untracked.
    let (mut app, base) = app_in_repo("pc_test_f3_deleted_back");
    app.run_action(Action::GitChanges).unwrap();
    app.quick_view = true;
    app.preview_focus = true;
    select_change(&mut app, Group::Staged, "same.txt");
    app.sync_preview_scroll();
    assert!(!app.preview_cycles_diff());
    assert!(preview::diff_request(&app.left).is_some(), "the deletion");
    assert_eq!(preview_tile(&app, "F3"), Some(("Hex", false)));
    // Its untracked row goes round as any new file.
    select_change(&mut app, Group::Untracked, "same.txt");
    app.sync_preview_scroll();
    assert!(app.preview_cycles_diff());
    std::fs::remove_dir_all(&base).unwrap();
}

/// The Left and Right menus act on their own pane, whichever is active:
/// its view (Brief is Full with no column), its sort (the one in use
/// again turns it around) and Re-read.
#[test]
fn left_and_right_menus_act_on_their_own_pane() {
    let (mut app, dir) = app_with_files("pane_menus", &[("a.txt", b"aaa"), ("b.rs", b"b")]);
    app.active = Side::Left;
    let right = |item| Action::Pane(Side::Right, item);
    app.run_action(right(PaneItem::Brief)).unwrap();
    assert!(app.right.view.brief && !app.left.view.brief);
    assert_eq!(app.menu_shortcut(right(PaneItem::Brief)), Some("(*)"));
    assert_eq!(app.menu_shortcut(right(PaneItem::Full)), Some("( )"));
    assert_eq!(
        app.menu_shortcut(Action::Pane(Side::Left, PaneItem::Full)),
        Some("(*)")
    );
    // In Brief no column is ticked, and none is gray.
    for item in [PaneItem::Size, PaneItem::Date, PaneItem::Time] {
        assert!(app.action_enabled(right(item)), "{item:?} on in Brief");
        assert_eq!(app.menu_shortcut(right(item)), Some("[ ]"));
        assert!(app.action_enabled(Action::Pane(Side::Left, item)));
    }
    // Full brings back the columns there were.
    app.run_action(right(PaneItem::Full)).unwrap();
    assert!(!app.right.view.brief);
    for item in [PaneItem::Size, PaneItem::Date, PaneItem::Time] {
        assert_eq!(app.menu_shortcut(right(item)), Some("[x]"));
    }
    // Unticking them all is Brief.
    for item in [PaneItem::Size, PaneItem::Date, PaneItem::Time] {
        app.run_action(right(item)).unwrap();
        assert_eq!(app.menu_shortcut(right(item)), Some("[ ]"));
    }
    assert!(app.right.view.brief);
    assert_eq!(app.menu_shortcut(right(PaneItem::Brief)), Some("(*)"));
    // A column ticked in Brief: Full with just that one.
    app.run_action(right(PaneItem::Date)).unwrap();
    assert_eq!(
        app.right.view,
        PaneView {
            brief: false,
            size: false,
            date: true,
            time: false,
            tree: false,
            two_columns: false,
        }
    );
    // Brief and back keeps it so; Full from none ticked is all three.
    app.run_action(right(PaneItem::Brief)).unwrap();
    app.run_action(right(PaneItem::Full)).unwrap();
    assert!(app.right.view.date && !app.right.view.size && !app.right.view.time);
    app.run_action(right(PaneItem::Date)).unwrap();
    assert!(app.right.view.brief);
    app.run_action(right(PaneItem::Full)).unwrap();
    assert_eq!(app.right.view, PaneView::default());
    assert_eq!(app.left.view, PaneView::default());

    // Sorting: only the right pane, the arrow on its item, and again the
    // other way.
    let by_type = right(PaneItem::Sort(SortKey::Extension));
    assert_eq!(app.menu_label(by_type), "Extension (Type)");
    app.run_action(by_type).unwrap();
    assert_eq!(
        (app.right.sort_key, app.right.sort_reversed),
        (SortKey::Extension, false)
    );
    assert_eq!(app.left.sort_key, SortKey::Name);
    assert_eq!(app.menu_label(by_type), "Extension (Type) \u{2191}");
    assert_eq!(app.menu_shortcut(by_type), Some("(*)"));
    assert_eq!(
        app.menu_shortcut(right(PaneItem::Sort(SortKey::Name))),
        Some("( )")
    );
    app.run_action(by_type).unwrap();
    assert!(app.right.sort_reversed);
    assert_eq!(app.menu_label(by_type), "Extension (Type) \u{2193}");
    app.run_action(right(PaneItem::Sort(SortKey::Size)))
        .unwrap();
    assert_eq!(
        (app.right.sort_key, app.right.sort_reversed),
        (SortKey::Size, false)
    );
    assert_eq!(app.active, Side::Left);

    // Re-read: the right pane lists what's new, the left one not yet.
    std::fs::write(dir.join("c.txt"), "c").unwrap();
    let listed = |pane: &Pane| pane.entries.iter().any(|e| e.name == "c.txt");
    app.run_action(right(PaneItem::Reread)).unwrap();
    assert!(listed(&app.right) && !listed(&app.left));
    app.run_action(Action::Pane(Side::Left, PaneItem::Reread))
        .unwrap();
    assert!(listed(&app.left));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Each pane's view is kept for the next start, in a file of its own
/// (the settings file stays switches only).
#[test]
fn pane_views_are_remembered() {
    let config = own_settings_dir("pane_views");
    let mut app = App::new().unwrap();
    assert_eq!(app.left.view, PaneView::default());
    app.run_action(Action::Pane(Side::Left, PaneItem::Brief))
        .unwrap();
    app.run_action(Action::Pane(Side::Right, PaneItem::Date))
        .unwrap();
    assert!(!config.join("settings").exists());
    let again = App::new().unwrap();
    assert!(again.left.view.brief);
    assert_eq!(
        again.right.view,
        PaneView {
            date: false,
            ..PaneView::default()
        }
    );
    state::test_dir::set(None);
    std::fs::remove_dir_all(&config).unwrap();
}

/// A pane showing Git Changes has its Left/Right menu all gray: the menu
/// still opens, draws (tall or short), scrolls and steps without
/// getting stuck, and Enter only says why. The editor leaves the menus
/// on, for when the panes show again.
#[test]
fn an_all_gray_pane_menu_opens_and_says_why() {
    let (mut app, base) = app_in_repo("pc_test_changes_pane_menu");
    app.run_action(Action::GitChanges).unwrap();
    assert!(app.left.in_changes());
    let draw = |app: &mut App, height| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    };
    let left = app.menu_category_for('l').unwrap();
    app.open_menu_at(left);
    let items = app.menu_bar()[left].items;
    assert!(items.iter().all(|&a| !app.action_enabled(a)));
    for height in [24, 10, 6] {
        draw(&mut app, height);
        assert!(!app.menu_item_tiles.is_empty(), "height {height}");
        app.menu_down();
        app.menu_up();
        app.menu_wheel(true);
        draw(&mut app, height);
    }
    app.confirm_menu_selection().unwrap();
    assert!(!app.menu_open);
    assert_eq!(app.left.view, PaneView::default());
    let note = app.error_dialog.take().unwrap();
    assert!(
        note.contains("Left > Full") && note.contains("Ctrl+G"),
        "{note}"
    );
    // The right pane's are on.
    assert!(app.action_enabled(Action::Pane(Side::Right, PaneItem::Brief)));
    std::fs::remove_dir_all(&base).unwrap();
}

/// Enter after a Space in the same dropdown only closes it; a new opening,
/// or another menu reached with ←/→, applies on Enter again.
#[test]
fn enter_after_space_only_closes_the_menu() {
    let (mut app, dir) = app_with_files("menu_space_enter", &[("a.txt", b"")]);
    let left = app.menu_category_for('l').unwrap();
    let pick = |app: &mut App, action: Action| {
        app.menu_item = app.menu_bar()[app.menu_category]
            .items
            .iter()
            .position(|&a| a == action)
            .unwrap();
    };
    let brief = |side| Action::Pane(side, PaneItem::Brief);
    let full = Action::Pane(Side::Left, PaneItem::Full);

    app.open_menu_at(left);
    pick(&mut app, brief(Side::Left));
    app.menu_space().unwrap();
    assert!(app.menu_open && app.left.view.brief);
    pick(&mut app, full);
    app.menu_enter().unwrap();
    assert!(!app.menu_open);
    assert!(app.left.view.brief, "Enter applied nothing");

    app.open_menu_at(left);
    pick(&mut app, full);
    app.menu_enter().unwrap();
    assert!(!app.menu_open && !app.left.view.brief);

    // ← and → switch to another menu: its Enter applies.
    app.open_menu_at(left);
    pick(&mut app, brief(Side::Left));
    app.menu_space().unwrap();
    app.menu_right();
    app.menu_left();
    assert_eq!(app.menu_category, left);
    pick(&mut app, full);
    app.menu_enter().unwrap();
    assert!(!app.menu_open && !app.left.view.brief);

    // Space elsewhere (Options' Settings) applies nothing, so Enter does.
    app.open_menu_at(app.menu_category_for('o').unwrap());
    app.menu_space().unwrap();
    assert!(!app.menu_space_applied);
    app.menu_enter().unwrap();
    assert!(!app.menu_open && app.dialog_is_settings());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pane_menus_stay_on_while_editing() {
    let (mut app, dir) = app_with_files("pane_menus_editing", &[("a.txt", b"")]);
    app.run_action(Action::Edit).unwrap();
    assert!(app.editor_has_focus());
    assert_eq!(app.menu_bar()[4].title, "Left");
    assert!(app.action_enabled(Action::Pane(Side::Left, PaneItem::Brief)));
    assert!(app.action_enabled(Action::Pane(Side::Right, PaneItem::Sort(SortKey::Size))));
    app.run_action(Action::Pane(Side::Right, PaneItem::Brief))
        .unwrap();
    assert!(app.right.view.brief);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A left pane in the tree on `root/{a.txt, sub/{a.txt, b.txt, inner/f.txt}}`
/// with `sub` and `sub/inner` open; the right pane on an empty `out`.
fn tree_app(name: &str) -> (App, PathBuf, PathBuf) {
    let base = fs_ops::test_dir(&format!("pc_test_tree_{name}"));
    let root = base.join("root");
    let out = base.join("out");
    std::fs::create_dir_all(root.join("sub/inner")).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(root.join("a.txt"), "top\n").unwrap();
    std::fs::write(root.join("sub/a.txt"), "nested a\n").unwrap();
    std::fs::write(root.join("sub/b.txt"), "nested b\n").unwrap();
    std::fs::write(root.join("sub/inner/f.txt"), "deep\n").unwrap();
    let mut app = app_with_panes(&root, &out);
    app.builtin_editor = true;
    app.run_action(Action::Pane(Side::Left, PaneItem::Tree))
        .unwrap();
    assert!(app.left.tree_active());
    for dir in ["sub", "sub/inner"] {
        select(&mut app, dir);
        app.tree_right();
    }
    (app, root, base)
}

#[test]
fn copy_delete_preview_and_edit_act_on_a_nested_file_where_it_is() {
    let (mut app, root, base) = tree_app("file_ops");
    // Copied into the other pane under its own name.
    select(&mut app, "sub/inner/f.txt");
    app.request_copy();
    match &app.dialog {
        Dialog::Transfer(transfer) => assert_eq!(
            transfer.items,
            [("f.txt".to_string(), root.join("sub/inner/f.txt"))]
        ),
        _ => panic!("no copy dialog"),
    }
    app.confirm_dialog().unwrap();
    wait_for_job(&mut app);
    assert_eq!(
        std::fs::read_to_string(base.join("out/f.txt")).unwrap(),
        "deep\n"
    );
    // The quick view and F4.
    match preview::build_preview(&app.left) {
        preview::PreviewContent::Text(lines) => assert_eq!(lines[0], "deep"),
        _ => panic!("no text preview"),
    }
    assert_eq!(preview::syntax_name(&app.left).as_deref(), Some("f.txt"));
    app.run_action(Action::Edit).unwrap();
    assert_eq!(
        app.editor.as_ref().unwrap().path,
        root.join("sub/inner/f.txt")
    );
    app.close_editor();
    // Deleted for good, the rest still there.
    select(&mut app, "sub/b.txt");
    app.run_action(Action::DeletePermanently).unwrap();
    match &app.dialog {
        Dialog::Confirm { items, .. } => {
            assert_eq!(items, &[("b.txt".to_string(), root.join("sub/b.txt"))])
        }
        _ => panic!("no delete dialog"),
    }
    app.confirm_dialog().unwrap();
    assert!(!root.join("sub/b.txt").exists());
    assert!(root.join("sub/a.txt").exists() && root.join("a.txt").exists());
    // The tree stays open after the reload.
    assert!(app.left.entries.iter().any(|e| e.name == "sub/inner/f.txt"));
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn rename_and_mkdir_in_the_tree_work_where_the_cursor_is() {
    let (mut app, root, base) = tree_app("rename_mkdir");
    select(&mut app, "sub/a.txt");
    app.run_action(Action::Rename).unwrap();
    match &mut app.dialog {
        Dialog::Rename { field, src, .. } => {
            assert_eq!(field.text(), "a.txt");
            assert_eq!(src, &root.join("sub/a.txt"));
            *field = TextField::new("c.txt".to_string());
        }
        _ => panic!("no rename dialog"),
    }
    app.confirm_dialog().unwrap();
    assert!(root.join("sub/c.txt").exists() && root.join("a.txt").exists());
    assert_eq!(app.left.entries[app.left.selected].name, "sub/c.txt");
    // A directory renamed stays open.
    select(&mut app, "sub/inner");
    app.run_action(Action::Rename).unwrap();
    if let Dialog::Rename { field, .. } = &mut app.dialog {
        *field = TextField::new("deep".to_string());
    }
    app.confirm_dialog().unwrap();
    assert!(app.left.entries.iter().any(|e| e.name == "sub/deep/f.txt"));
    // MkDir beside the row under the cursor, which then goes onto it.
    select(&mut app, "sub/c.txt");
    app.request_mkdir();
    type_text(&mut app, "made");
    app.activate_dialog_button().unwrap();
    assert!(root.join("sub/made").is_dir());
    assert_eq!(app.left.entries[app.left.selected].name, "sub/made");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn marks_from_different_levels_copy_together_unless_two_share_a_name() {
    let (mut app, root, base) = tree_app("marks_levels");
    for name in ["sub/inner/f.txt", "sub/b.txt"] {
        select(&mut app, name);
        app.active_pane().toggle_mark_selected();
    }
    app.request_copy();
    app.confirm_dialog().unwrap();
    wait_for_job(&mut app);
    assert!(base.join("out/f.txt").exists() && base.join("out/b.txt").exists());
    // Rename Selected works in one directory only.
    for name in ["sub/inner/f.txt", "sub/b.txt"] {
        select(&mut app, name);
        app.active_pane().toggle_mark_selected();
    }
    app.run_action(Action::RenameSelected).unwrap();
    assert!(app.error_dialog.take().unwrap().contains("one directory"));
    assert!(app.external_request.is_none());
    // `a.txt` at the top and in `sub`: they'd land on one another.
    app.active_pane().clear_marks();
    for name in ["a.txt", "sub/a.txt"] {
        select(&mut app, name);
        app.active_pane().toggle_mark_selected();
    }
    app.request_copy();
    assert!(app.error_dialog.take().unwrap().contains("a.txt"));
    assert!(matches!(app.dialog, Dialog::None));
    assert!(root.join("a.txt").exists());
    std::fs::remove_dir_all(&base).unwrap();
}

#[cfg(unix)]
#[test]
fn enter_runs_a_nested_program_by_its_path_from_the_pane() {
    use std::os::unix::fs::PermissionsExt;
    let (mut app, root, base) = tree_app("run_nested");
    let script = root.join("sub/run me.sh");
    std::fs::write(&script, [0u8, 1, 2]).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    app.left.reload().unwrap();
    select(&mut app, "sub/run me.sh");
    app.open_selected().unwrap();
    match app.external_request.take() {
        Some(ExternalRequest::Shell { command, cwd }) => {
            assert_eq!(command, "./'sub/run me.sh'");
            assert_eq!(cwd, root);
        }
        _ => panic!("no shell request"),
    }
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_nested_file_shows_its_own_git_marker_and_diff() {
    let (mut app, base) = app_in_repo("pc_test_tree_git");
    app.run_action(Action::Pane(Side::Left, PaneItem::Tree))
        .unwrap();
    select(&mut app, "src");
    app.tree_right();
    select(&mut app, "src/b.rs");
    let entry = app.left.entries[app.left.selected].clone();
    assert_eq!(
        app.left.git_kind_of(&entry),
        Some(crate::git::Kind::Modified)
    );
    let request = preview::diff_request(&app.left).unwrap();
    assert_eq!(request.path, "src/b.rs");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn the_tree_is_remembered_and_grey_in_an_archive() {
    let config = own_settings_dir("tree_view");
    let (mut app, root, base) = tree_app("remembered");
    let tree = Action::Pane(Side::Left, PaneItem::Tree);
    assert_eq!(app.menu_shortcut(tree), Some("[x]"));
    // Columns stay as they were with it on.
    assert_eq!(
        app.left.view,
        PaneView {
            tree: true,
            ..PaneView::default()
        }
    );
    let mut again = App::new().unwrap();
    assert!(again.left.view.tree && !again.right.view.tree);
    again.left = Pane::new(root.clone(), false).unwrap();
    again.left.view = app.left.view;
    again.left.reload().unwrap();
    assert!(again.left.tree_active());
    // In an archive: gray (and listed flat).
    crate::archive::tests::zip_with(&root.join("x.zip"), &[("d/f", b"f")]);
    app.left.reload().unwrap();
    enter(&mut app, "x.zip");
    assert!(app.left.in_archive());
    assert!(!app.action_enabled(tree));
    // Off and on again.
    select(&mut app, "..");
    app.run_action(Action::Open).unwrap();
    assert!(app.action_enabled(tree));
    app.run_action(tree).unwrap();
    assert_eq!(app.menu_shortcut(tree), Some("[ ]"));
    assert!(!App::new().unwrap().left.view.tree);
    state::test_dir::set(None);
    std::fs::remove_dir_all(&config).unwrap();
    std::fs::remove_dir_all(&base).unwrap();
}

/// One marked file is enough for Rename Selected: its name alone goes to
/// $EDITOR, and the edit renames it after the same confirmation.
#[test]
fn rename_selected_works_on_a_single_marked_file() {
    let (mut app, dir) = app_with_files("rename_one", &[("a.txt", b"a"), ("b.txt", b"b")]);
    app.builtin_editor = false;
    assert!(
        !app.action_enabled(Action::RenameSelected),
        "nothing marked"
    );
    select(&mut app, "a.txt");
    app.active_pane().toggle_mark_selected();
    assert!(app.action_enabled(Action::RenameSelected));
    app.run_action(Action::RenameSelected).unwrap();
    let Some(ExternalRequest::RenameSelected {
        list_file,
        dir: in_dir,
        names,
    }) = app.external_request.take()
    else {
        panic!("no editor asked for");
    };
    assert_eq!(names, ["a.txt"]);
    assert_eq!(std::fs::read_to_string(&list_file).unwrap(), "a.txt\n");
    std::fs::write(&list_file, "c.txt\n").unwrap();
    app.finish_bulk_rename(&list_file, in_dir, &names, true);
    assert!(matches!(app.dialog, Dialog::ConfirmRenameSelected { .. }));
    app.confirm_dialog().unwrap();
    assert!(dir.join("c.txt").exists() && !dir.join("a.txt").exists());
    assert!(dir.join("b.txt").exists());
    assert!(app.active_pane_ref().marked.is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Marks `names` in the left pane and opens Rename Selected on them.
fn rename_selected_in_builtin_editor(app: &mut App, names: &[&str]) {
    for name in names {
        select(app, name);
        app.active_pane().toggle_mark_selected();
    }
    app.run_action(Action::RenameSelected).unwrap();
    assert!(app.external_request.is_none(), "no $EDITOR");
}

fn rename_list_file(app: &App) -> PathBuf {
    app.editor
        .as_ref()
        .expect("the list in the editor")
        .path
        .clone()
}

/// With the built-in editor, Rename Selected's list opens in it full
/// screen; saved and closed, the same confirmation as after $EDITOR.
#[test]
fn rename_selected_edits_the_list_in_the_builtin_editor() {
    let (mut app, dir) = app_with_files(
        "rename_builtin",
        &[("a.txt", b"a"), ("b.txt", b"b"), ("c.txt", b"c")],
    );
    rename_selected_in_builtin_editor(&mut app, &["a.txt", "b.txt"]);
    let editor = app.editor.as_ref().unwrap();
    assert!(editor.full_screen);
    assert_eq!(
        editor.title.as_deref(),
        Some("Rename 2 items: one name per line, Ctrl+S then Esc")
    );
    let list_file = rename_list_file(&app);
    assert_eq!(
        std::fs::read_to_string(&list_file).unwrap(),
        "a.txt\nb.txt\n"
    );
    // F4 doesn't leave full screen, F2 and Save As don't move the list.
    app.editor_key(KeyCode::F(4), KeyModifiers::NONE).unwrap();
    assert!(app.editor.as_ref().unwrap().full_screen);
    assert!(!app.action_enabled(Action::SaveAs));
    assert!(!app.action_enabled(Action::Rename));
    app.editor_key(KeyCode::F(2), KeyModifiers::NONE).unwrap();
    assert!(matches!(app.dialog, Dialog::None));
    assert!(
        app.error_dialog
            .take()
            .unwrap()
            .contains("renaming selected")
    );
    // "a.txt" -> "x.txt", saved, closed: asked, then renamed.
    app.editor_key(KeyCode::Delete, KeyModifiers::NONE).unwrap();
    keys(&mut app, "x");
    app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
        .unwrap();
    app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert!(app.editor.is_none());
    assert!(matches!(app.dialog, Dialog::ConfirmRenameSelected { .. }));
    assert!(!list_file.exists(), "the list is gone");
    app.confirm_dialog().unwrap();
    assert!(dir.join("x.txt").exists() && !dir.join("a.txt").exists());
    assert!(dir.join("b.txt").exists() && dir.join("c.txt").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Closed without saving — Esc on the untouched list, or Don't Save — the
/// rename is off, its list gone; Save in the prompt goes on with it.
#[test]
fn rename_selected_in_the_builtin_editor_needs_a_save() {
    let (mut app, dir) = app_with_files("rename_builtin_unsaved", &[("a.txt", b"a")]);
    rename_selected_in_builtin_editor(&mut app, &["a.txt"]);
    assert_eq!(
        app.editor.as_ref().unwrap().title.as_deref(),
        Some("Rename 1 item: one name per line, Ctrl+S then Esc")
    );
    let list_file = rename_list_file(&app);
    app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert!(app.editor.is_none());
    assert!(matches!(app.dialog, Dialog::None));
    assert!(!list_file.exists());
    assert!(app.flash.as_ref().unwrap().0.contains("cancelled"));
    assert!(dir.join("a.txt").exists());

    // Edited, then Esc: Don't Save calls it off.
    rename_selected_in_builtin_editor(&mut app, &[]);
    let list_file = rename_list_file(&app);
    keys(&mut app, "z");
    app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert!(app.dialog_is_unsaved_changes());
    app.step_unsaved_focus(true);
    app.activate_unsaved_button();
    assert!(app.editor.is_none());
    assert!(matches!(app.dialog, Dialog::None));
    assert!(!list_file.exists());
    assert!(dir.join("a.txt").exists());

    // Edited, then Esc: Save goes on to the confirmation.
    rename_selected_in_builtin_editor(&mut app, &[]);
    let list_file = rename_list_file(&app);
    keys(&mut app, "z");
    app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    app.activate_unsaved_button();
    assert!(app.editor.is_none());
    assert!(!list_file.exists());
    let Dialog::ConfirmRenameSelected { plan, .. } = &app.dialog else {
        panic!("no confirmation");
    };
    assert_eq!(plan.renames.len(), 1);
    app.confirm_dialog().unwrap();
    assert!(dir.join("za.txt").exists());

    // Saved, edited on, then Don't Save: what was saved is renamed to.
    select(&mut app, "za.txt");
    rename_selected_in_builtin_editor(&mut app, &["za.txt"]);
    keys(&mut app, "s");
    app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
        .unwrap();
    keys(&mut app, "q");
    app.editor_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert!(app.dialog_is_unsaved_changes());
    app.step_unsaved_focus(true);
    app.activate_unsaved_button();
    assert!(matches!(app.dialog, Dialog::ConfirmRenameSelected { .. }));
    app.confirm_dialog().unwrap();
    assert!(dir.join("sza.txt").exists() && !dir.join("za.txt").exists());

    // A file being edited with unsaved changes isn't put aside for it.
    app.run_action(Action::Edit).unwrap();
    keys(&mut app, "x");
    app.set_list_focus(true);
    select(&mut app, "sza.txt");
    app.active_pane().toggle_mark_selected();
    app.run_action(Action::RenameSelected).unwrap();
    assert!(app.error_dialog.take().unwrap().contains("first"));
    assert!(
        app.editor.as_ref().unwrap().title.is_none(),
        "still the file"
    );
    assert!(app.editor.as_ref().unwrap().is_modified());
    app.editor = None;

    // Quitting with the list open: nothing renamed, the list gone.
    rename_selected_in_builtin_editor(&mut app, &[]);
    let list_file = rename_list_file(&app);
    app.editor_key(KeyCode::Char('s'), KeyModifiers::CONTROL)
        .unwrap();
    app.quit();
    assert!(!list_file.exists());
    assert!(matches!(app.dialog, Dialog::None));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Ctrl+U: the sides change places with all they show, the divider
/// mirrored, the keyboard with the same pane; and what's kept per side
/// for the next start goes along.
#[test]
fn swap_panels_swaps_everything_between_the_sides() {
    use crate::pane::SortKey;
    let config = own_settings_dir("swap");
    let (mut app, dir) = app_with_files("swap_panels", &[("a.txt", b"a"), ("b.txt", b"bb")]);
    app.right = Pane::new(dir.join("sub"), false).unwrap();
    select(&mut app, "b.txt");
    app.active_pane().toggle_mark_selected();
    app.run_action(Action::Pane(Side::Left, PaneItem::Brief))
        .unwrap();
    app.run_action(Action::Pane(Side::Left, PaneItem::Sort(SortKey::Size)))
        .unwrap();
    select(&mut app, "a.txt");
    app.set_split(300);
    app.quick_view = true;
    assert!(app.action_enabled(Action::SwapPanels));
    assert_eq!(app.menu_shortcut(Action::SwapPanels), Some("Ctrl+U"));

    app.run_action(Action::SwapPanels).unwrap();
    assert_eq!(app.active, Side::Right);
    assert_eq!(app.right.real_dir(), dir.as_path());
    assert_eq!(app.left.real_dir(), dir.join("sub").as_path());
    assert!(app.right.view.brief && !app.left.view.brief);
    assert_eq!(app.right.sort_key, SortKey::Size);
    assert!(app.right.marked.contains("b.txt"));
    assert_eq!(app.right.selected_entry().unwrap().name, "a.txt");
    assert_eq!(app.split, 700);
    // The quick view stays beside the same pane: now on the left.
    assert!(app.quick_view);
    let (views, split) = (state::load_views().unwrap(), state::load_split());
    assert!(views.1.brief && !views.0.brief);
    assert_eq!(split, Some(700));
    assert_eq!(state::load_sorts().unwrap().1.0, SortKey::Size);

    // And back; equal panes stay equal.
    app.set_split(EQUAL_SPLIT);
    app.swap_panels();
    assert_eq!(app.active, Side::Left);
    assert_eq!(app.left.real_dir(), dir.as_path());
    assert_eq!(app.split, EQUAL_SPLIT);

    // The editor beside the list goes along; on the whole screen there's
    // nothing to swap.
    app.quick_view = false;
    app.run_action(Action::Edit).unwrap();
    assert!(app.editor.is_some());
    app.swap_panels();
    assert_eq!(app.active, Side::Right);
    assert!(app.editor.is_some());
    app.editor.as_mut().unwrap().full_screen = true;
    assert!(!app.action_enabled(Action::SwapPanels));
    app.swap_panels();
    assert_eq!(app.active, Side::Right);
    state::test_dir::set(None);
    std::fs::remove_dir_all(&config).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_full_path_prompt_is_off_by_default_and_remembered() {
    let config = own_settings_dir("full_path_prompt");
    // A fresh config, and one from before the setting: the folder name.
    assert!(!App::new().unwrap().full_path_prompt);
    std::fs::write(
        config.join("settings"),
        "column_headers=true\npane_totals=true\n",
    )
    .unwrap();
    assert!(!App::new().unwrap().full_path_prompt);
    // Switched on in Settings and saved: on again next start.
    let mut app = App::new().unwrap();
    app.run_action(Action::Settings).unwrap();
    if let Dialog::Settings { selected, .. } = &mut app.dialog {
        *selected = SettingItem::ALL
            .iter()
            .position(|i| *i == SettingItem::FullPathPrompt)
            .unwrap();
    }
    app.settings_select_left();
    assert!(app.full_path_prompt);
    app.settings_save();
    let saved = std::fs::read_to_string(config.join("settings")).unwrap();
    assert!(
        saved.lines().any(|l| l == "full_path_prompt=true"),
        "{saved}"
    );
    assert!(App::new().unwrap().full_path_prompt);
    state::test_dir::set(None);
    std::fs::remove_dir_all(&config).unwrap();
}

/// Space on any menu switch, not only the Left/Right menus': Options >
/// Wrap Lines ticks with the menu left open; on a plain item it does nothing.
#[test]
fn space_ticks_wrap_lines_in_options_and_keeps_the_menu_open() {
    let (mut app, dir) = app_with_files("menu_space_wrap", &[("a.txt", b"x\n")]);
    app.quick_view = true;
    let options = app.menu_category_for('o').unwrap();
    app.open_menu_at(options);
    let item = |app: &App, action: Action| {
        app.menu_bar()[app.menu_category]
            .items
            .iter()
            .position(|&a| a == action)
            .unwrap()
    };
    app.menu_item = item(&app, Action::WrapLines);
    let before = app.wrap_lines;
    app.menu_space().unwrap();
    assert!(app.menu_open);
    assert_ne!(app.wrap_lines, before);
    app.menu_enter().unwrap();
    assert!(!app.menu_open);
    assert_ne!(app.wrap_lines, before, "Enter only closed the menu");

    app.open_menu_at(options);
    app.menu_item = item(&app, Action::Settings);
    app.menu_space().unwrap();
    assert!(app.menu_open && !app.dialog_is_settings());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Polls Git Push or Pull along until it's done with git or shows what it
/// found; the test fails if git takes too long.
fn settle_git_op(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.git_op.is_some() {
        assert!(Instant::now() < deadline, "git took too long");
        std::thread::sleep(Duration::from_millis(5));
        app.poll_git_op();
    }
}

/// Command's git items that run git on the repo (not the Changes view).
const GIT_OPS: [Action; 4] = [
    Action::GitFetch,
    Action::GitPull,
    Action::GitCommit,
    Action::GitPush,
];

#[test]
fn the_command_menu_s_git_section_goes_changes_fetch_pull_commit_push() {
    let command = crate::menu::MENU_BAR
        .iter()
        .find(|category| category.title == "Command")
        .unwrap();
    let start = command
        .items
        .iter()
        .position(|item| *item == Action::GitChanges)
        .unwrap();
    assert_eq!(command.items[start - 1], Action::Separator);
    assert_eq!(
        command.items[start..start + 6],
        [
            Action::GitChanges,
            Action::GitFetch,
            Action::GitPull,
            Action::GitCommit,
            Action::GitPush,
            Action::Separator,
        ]
    );
    let labels: Vec<&str> = command.items[start..start + 5]
        .iter()
        .map(Action::label)
        .collect();
    assert_eq!(
        labels,
        [
            "Git Changes",
            "Git Fetch",
            "Git Pull",
            "Git Commit",
            "Git Push"
        ]
    );
}

#[test]
fn git_push_and_pull_are_greyed_outside_a_repo_and_without_git() {
    let base = std::env::temp_dir().join("pc_test_git_push_greyed");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let app = app_with_panes(&base, &base);
    assert!(app.git_status);
    // No status: not a repo.
    for action in GIT_OPS {
        assert!(!app.action_enabled(action), "{action:?}");
    }
    // In one, as git said.
    let (mut app, repo) = app_in_repo("pc_test_git_push_greyed_repo");
    for action in GIT_OPS {
        assert!(app.action_enabled(action), "{action:?}");
    }
    // One at a time.
    app.run_action(Action::GitPush).unwrap();
    assert!(app.git_op.is_some());
    for action in GIT_OPS {
        assert!(!app.action_enabled(action), "{action:?}");
    }
    app.git_op = None;
    // Without git: greyed, and a note says why.
    app.git_available = false;
    for action in GIT_OPS {
        assert!(!app.action_enabled(action), "{action:?}");
        app.run_action(action).unwrap();
        assert!(app.git_op.is_none());
        assert_eq!(app.error_dialog.take().as_deref(), Some("git not found"));
    }
    std::fs::remove_dir_all(&base).unwrap();
    std::fs::remove_dir_all(&repo).unwrap();
}

#[test]
fn git_push_and_pull_with_the_git_status_setting_off_go_by_the_dot_git() {
    let base = std::env::temp_dir().join("pc_test_git_push_setting_off");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("repo/.git")).unwrap();
    std::fs::create_dir_all(base.join("plain")).unwrap();
    let mut app = app_with_panes(&base.join("repo"), &base.join("plain"));
    app.git_status = false;
    assert!(app.action_enabled(Action::GitPush));
    app.active = Side::Right;
    assert!(!app.action_enabled(Action::GitPush));
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn git_push_from_the_menu_asks_pushes_and_says_so() {
    use crate::git::test_repo::*;
    if !has_git() {
        return;
    }
    let name = "pc_test_git_push_app";
    let work = with_origin(name, &[("a.txt", "a\n")]);
    push(&work);
    let branch = git(&work, &["symbolic-ref", "--short", "HEAD"]);
    let mut app = app_with_panes(&work, &work);

    // Nothing ahead: said in passing, no dialog.
    app.run_action(Action::GitPush).unwrap();
    settle_git_op(&mut app);
    assert!(matches!(app.dialog, Dialog::None));
    assert_eq!(app.flash.take().unwrap().0, "Nothing to push");

    for file in ["b.txt", "c.txt"] {
        std::fs::write(work.join(file), "x\n").unwrap();
        commit_all(&work, file);
    }
    app.run_action(Action::GitPush).unwrap();
    settle_git_op(&mut app);
    let Dialog::ConfirmGit(request) = &app.dialog else {
        panic!("no dialog");
    };
    assert_eq!(
        request.question,
        [format!("Push 2 commits to origin/{branch}?")]
    );
    assert!(!app.dialog_cancel_focused, "Push is the default");
    // Cancel: nothing runs.
    app.cancel_dialog();
    assert!(app.git_op.is_none());

    app.run_action(Action::GitPush).unwrap();
    settle_git_op(&mut app);
    app.confirm_dialog().unwrap();
    assert!(app.git_op.as_ref().is_some_and(GitOp::is_running));
    assert!(app.git_pending(), "the loop keeps polling");
    settle_git_op(&mut app);
    assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
    assert_eq!(
        app.flash.take().unwrap().0,
        format!("Pushed 2 commits to origin/{branch}")
    );
    assert!(app.left.git.is_waiting(), "git status asked again");
    assert!(matches!(
        crate::git_remote::look(&work),
        crate::git_remote::Branch::Tracking { ahead: Some(0), .. }
    ));
    remove(name);
}

#[test]
fn a_diverged_git_pull_shows_git_s_message_in_the_error_box() {
    use crate::git::test_repo::*;
    if !has_git() {
        return;
    }
    let name = "pc_test_git_pull_app";
    let work = with_origin(name, &[("a.txt", "a\n")]);
    push(&work);
    let other = clone_origin(name, "other");
    std::fs::write(other.join("theirs.txt"), "x\n").unwrap();
    commit_all(&other, "theirs");
    git(&other, &["push", "-q"]);
    let mut app = app_with_panes(&work, &work);

    // Behind only: a fast-forward.
    app.run_action(Action::GitPull).unwrap();
    settle_git_op(&mut app);
    let Dialog::ConfirmGit(request) = &app.dialog else {
        panic!("no dialog");
    };
    assert_eq!(request.button, "Pull");
    app.confirm_dialog().unwrap();
    settle_git_op(&mut app);
    let short = git(&work, &["rev-parse", "--short", "HEAD"]);
    assert_eq!(
        app.flash.take().unwrap().0,
        format!("Pulled: fast-forward to {short}")
    );
    assert!(app.left.entries.iter().any(|e| e.name == "theirs.txt"));

    // Diverged: refused, git's words in the error box.
    std::fs::write(other.join("more.txt"), "x\n").unwrap();
    commit_all(&other, "more");
    git(&other, &["push", "-q"]);
    std::fs::write(work.join("ours.txt"), "x\n").unwrap();
    let ours = commit_all(&work, "ours");
    app.run_action(Action::GitPull).unwrap();
    settle_git_op(&mut app);
    app.confirm_dialog().unwrap();
    settle_git_op(&mut app);
    let error = app.error_dialog.take().unwrap();
    assert!(!app.error_dialog_is_notice);
    assert!(error.starts_with("Git Pull failed: "), "{error}");
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), ours);
    remove(name);
}

#[test]
fn git_fetch_runs_unasked_and_says_how_far_behind_the_upstream_is() {
    use crate::git::test_repo::*;
    if !has_git() {
        return;
    }
    let name = "pc_test_git_fetch_app";
    let work = with_origin(name, &[("a.txt", "a\n")]);
    push(&work);
    let branch = git(&work, &["symbolic-ref", "--short", "HEAD"]);
    let other = clone_origin(name, "other");
    for file in ["b.txt", "c.txt", "d.txt"] {
        std::fs::write(other.join(file), "x\n").unwrap();
        commit_all(&other, file);
    }
    git(&other, &["push", "-q"]);
    let mut app = app_with_panes(&work, &work);
    let head = git(&work, &["rev-parse", "HEAD"]);

    app.run_action(Action::GitFetch).unwrap();
    // No dialog at any point: it runs.
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.git_op.is_some() {
        assert!(Instant::now() < deadline, "git took too long");
        assert!(matches!(app.dialog, Dialog::None));
        std::thread::sleep(Duration::from_millis(5));
        app.poll_git_op();
    }
    assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
    assert_eq!(
        app.flash.take().unwrap().0,
        format!("Fetched: origin/{branch} is 3 commits ahead")
    );
    assert!(app.left.git.is_waiting(), "git status asked again");
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), head);
    // The status row's behind count comes from it.
    let fresh = crate::git::query(&work).unwrap();
    assert_eq!(fresh.status.behind, 3);
    remove(name);
}

#[test]
fn git_fetch_without_a_remote_notes_it_and_a_failing_one_shows_the_error_box() {
    use crate::git::test_repo::*;
    if !has_git() {
        return;
    }
    let name = "pc_test_git_fetch_no_remote";
    let work = with_origin(name, &[("a.txt", "a\n")]);
    git(&work, &["remote", "remove", "origin"]);
    let mut app = app_with_panes(&work, &work);
    app.run_action(Action::GitFetch).unwrap();
    settle_git_op(&mut app);
    assert_eq!(
        app.error_dialog.take().as_deref(),
        Some("No remote to fetch from")
    );
    assert!(app.error_dialog_is_notice);

    let gone = work.parent().unwrap().join("gone.git");
    git(&work, &["remote", "add", "origin", &gone.to_string_lossy()]);
    app.run_action(Action::GitFetch).unwrap();
    settle_git_op(&mut app);
    let error = app.error_dialog.take().unwrap();
    assert!(!app.error_dialog_is_notice);
    assert!(error.starts_with("Git Fetch failed: "), "{error}");
    assert!(app.flash.is_none());
    remove(name);
}

/// The Changes view of `app`'s left pane, once git has answered again
/// and `done` says it shows what's wanted.
fn changes_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(app) {
        assert!(Instant::now() < deadline, "the view never followed");
        std::thread::sleep(Duration::from_millis(5));
        app.poll_git();
    }
}

#[test]
fn git_commit_asks_for_a_message_commits_what_s_staged_and_the_view_follows() {
    use crate::git::test_repo::*;
    if !has_git() {
        return;
    }
    let name = "pc_test_git_commit_app";
    let work = with_origin(name, &[("a.txt", "a\n")]);
    push(&work);
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        // No hooks of the user's (a global `core.hooksPath`).
        ("core.hooksPath", ".git/hooks"),
    ] {
        git(&work, &["config", key, value]);
    }
    let branch = git(&work, &["symbolic-ref", "--short", "HEAD"]);
    let mut app = app_with_panes(&work, &work);

    // Nothing staged: a note, no dialog.
    std::fs::write(work.join("a.txt"), "changed\n").unwrap();
    app.run_action(Action::GitCommit).unwrap();
    settle_git_op(&mut app);
    assert!(matches!(app.dialog, Dialog::None));
    assert_eq!(
        app.error_dialog.take().as_deref(),
        Some("Nothing staged to commit (F2 in Git Changes stages a file)")
    );
    assert!(app.error_dialog_is_notice);

    for file in ["b.txt", "c.txt"] {
        std::fs::write(work.join(file), "x\n").unwrap();
    }
    git(&work, &["add", "a.txt", "b.txt", "c.txt"]);
    changes_now(&mut app, &work);
    assert_eq!(
        change_rows(&app),
        ["Staged M a.txt", "Staged A b.txt", "Staged A c.txt"]
    );
    app.run_action(Action::GitCommit).unwrap();
    settle_git_op(&mut app);
    let Dialog::GitCommit(commit) = &app.dialog else {
        panic!("no dialog");
    };
    assert_eq!(
        commit.prep.question(),
        format!("Commit 3 staged files on {branch}")
    );
    assert!(commit.editing, "the field has the keys");
    assert!(app.dialog_has_field());

    // An empty message: refused, the dialog stays for one.
    app.dialog_field_insert(' ');
    app.activate_dialog_button().unwrap();
    assert!(matches!(app.dialog, Dialog::GitCommit(_)));
    assert!(app.git_op.is_none());
    assert_eq!(
        app.error_dialog.take().as_deref(),
        Some("Type a commit message first")
    );
    // Cancel: nothing committed.
    app.cancel_dialog();
    let head = git(&work, &["rev-parse", "HEAD"]);

    app.run_action(Action::GitCommit).unwrap();
    settle_git_op(&mut app);
    for c in "Three files".chars() {
        app.dialog_field_insert(c);
    }
    // Enter from the field commits.
    app.activate_dialog_button().unwrap();
    assert!(matches!(app.dialog, Dialog::None));
    assert!(app.git_op.as_ref().is_some_and(GitOp::is_running));
    settle_git_op(&mut app);
    assert!(app.error_dialog.is_none(), "{:?}", app.error_dialog);
    let short = git(&work, &["rev-parse", "--short", "HEAD"]);
    assert_eq!(
        app.flash.take().unwrap().0,
        format!("Committed {short}: Three files")
    );
    assert_ne!(git(&work, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&work, &["log", "-1", "--format=%s"]), "Three files");
    // The view: nothing staged any more, the commit under Unpushed.
    assert!(app.left.git.is_waiting(), "git status asked again");
    changes_until(&mut app, |app| {
        change_rows(app).is_empty() && commit_subjects(app) == ["Three files"]
    });
    remove(name);
}

/// Two Columns: a switch in the Left/Right menu (Space ticks it with the
/// menu open), for that pane, kept in `views` for the next start.
#[test]
fn two_columns_is_a_switch_kept_for_the_next_start() {
    let config = own_settings_dir("two_columns");
    let (mut app, dir) = app_with_files("two_columns_switch", &[("a.txt", b"")]);
    let two = Action::Pane(Side::Right, PaneItem::TwoColumns);
    app.run_action(Action::Pane(Side::Right, PaneItem::Brief))
        .unwrap();
    assert_eq!(app.menu_shortcut(two), Some("[ ]"));
    // Space on it with the Right menu open.
    let right = app.menu_category_for('r').unwrap();
    app.open_menu_at(right);
    while app.menu_bar()[app.menu_category].items[app.menu_item] != two {
        app.menu_down();
    }
    app.menu_space().unwrap();
    assert!(app.menu_open);
    assert!(app.right.view.two_columns && !app.left.view.two_columns);
    assert_eq!(app.menu_shortcut(two), Some("[x]"));
    let saved = std::fs::read_to_string(config.join("views")).unwrap();
    assert!(saved.lines().nth(1).unwrap().ends_with(" two"), "{saved}");
    let again = App::new().unwrap();
    assert!(again.right.view.two_columns && again.right.view.brief);
    assert!(!again.left.view.two_columns);
    state::test_dir::set(None);
    std::fs::remove_dir_all(&config).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A copy's flash: characters within a line, else the lines it spans, a
/// last one only begun at its start not counted.
#[test]
fn copied_note_counts_chars_in_a_line_and_lines_across() {
    use crate::app::copied_note;
    use crate::editor::Pos;
    assert_eq!(
        copied_note(Pos::new(0, 2), Pos::new(0, 36), &"x".repeat(34)),
        "Copied 34 chars"
    );
    assert_eq!(
        copied_note(Pos::new(3, 0), Pos::new(3, 1), "ż"),
        "Copied 1 char"
    );
    assert_eq!(
        copied_note(Pos::new(0, 4), Pos::new(11, 2), ""),
        "Copied 12 lines"
    );
    assert_eq!(
        copied_note(Pos::new(0, 0), Pos::new(1, 0), "a\n"),
        "Copied 1 line"
    );
}

/// The Changes view's History once git has given what it was asked for:
/// its subjects.
fn history_now(app: &mut App) -> Vec<String> {
    poll_until(app, |app| {
        let history = &app.left.changes.as_ref().unwrap().history;
        !history.is_reading()
    });
    let changes = app.left.changes.as_ref().unwrap();
    let history = &changes.history.commits;
    history.iter().map(|h| h.commit.subject.clone()).collect()
}

#[test]
fn history_leaves_out_the_unpushed_commits_and_reads_again_when_head_moves() {
    use crate::git::test_repo::*;
    if !has_git() {
        return;
    }
    let name = "pc_test_changes_history";
    let work = with_origin(name, &[("a.txt", "a\n")]);
    commit_all(&work, "pushed");
    push(&work);
    // Someone else pushes; this branch, fetched, is one ahead and one
    // behind: neither the unpushed nor origin's new commit is History.
    let other = clone_origin(name, "other");
    commit_all(&other, "theirs");
    git(&other, &["push", "-q", "origin", "HEAD"]);
    commit_all(&work, "mine");
    git(&work, &["fetch", "-q"]);

    let mut app = app_with_panes(&work, &work);
    changes_now(&mut app, &work);
    assert_eq!(commit_subjects(&app), ["mine"]);
    assert_eq!(history_now(&mut app), ["pushed", "first"]);
    let changes = app.left.changes.as_ref().unwrap();
    assert!(changes.history.done, "fewer than a page: all of it");

    // Enter on History's last commit: in, as on an unpushed one.
    app.left.move_to_bottom();
    let changes = app.left.changes.as_ref().unwrap();
    assert_eq!(changes.selected_commit().unwrap().subject, "first");
    app.run_action(Action::Open).unwrap();
    poll_until(&mut app, |app| {
        !app.left.changes.as_ref().unwrap().is_reading_commit()
    });
    let view = app.left.changes.as_ref().unwrap().commit.as_ref().unwrap();
    assert_eq!(view.commit.subject, "first");
    let files: Vec<&str> = view.file_list().iter().map(|f| f.path.as_str()).collect();
    assert_eq!(files, ["a.txt"]);

    // A new commit: History read again from the top, the commit entered
    // kept, and `..` back onto it.
    commit_all(&work, "newer");
    changes_now(&mut app, &work);
    assert_eq!(commit_subjects(&app), ["newer", "mine"]);
    assert_eq!(history_now(&mut app), ["pushed", "first"]);
    let changes = app.left.changes.as_mut().unwrap();
    assert!(changes.commit.is_some(), "a History commit isn't left");
    changes.leave_commit();
    assert_eq!(changes.selected_commit().unwrap().subject, "first");
    remove(name);
}

#[test]
fn history_reads_the_next_page_near_the_end_and_none_without_commits() {
    use crate::git::test_repo::*;
    if !has_git() {
        return;
    }
    let name = "pc_test_changes_history_pages";
    // Never pushed: no upstream, so all of HEAD's history.
    let work = with_origin(name, &[("a.txt", "a\n")]);
    for n in 1..=crate::git::HISTORY_PAGE + 4 {
        git(
            &work,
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
                "--allow-empty",
                "-m",
                &format!("c{n}"),
            ],
        );
    }
    let mut app = app_with_panes(&work, &work);
    changes_now(&mut app, &work);
    let first = history_now(&mut app);
    assert_eq!(first.len(), crate::git::HISTORY_PAGE, "one page at first");
    assert_eq!(first[0], format!("c{}", crate::git::HISTORY_PAGE + 4));
    let changes = app.left.changes.as_ref().unwrap();
    assert!(!changes.history.done);
    assert!(commit_subjects(&app).is_empty());

    // Near the end: the rest.
    app.left.move_to_bottom();
    app.left.changes.as_mut().unwrap().poll_history_for_test();
    let all = history_now(&mut app);
    assert_eq!(all.len(), crate::git::HISTORY_PAGE + 5);
    assert_eq!(all.last().map(String::as_str), Some("first"));
    let changes = app.left.changes.as_ref().unwrap();
    assert!(changes.history.done);
    // The cursor stayed where it was.
    assert_eq!(changes.selected, crate::git::HISTORY_PAGE - 1);
    remove(name);

    // No commits yet: no History, and nothing asked.
    let empty = std::env::temp_dir().join("pc_test_changes_history_empty");
    let _ = std::fs::remove_dir_all(&empty);
    std::fs::create_dir_all(&empty).unwrap();
    git(&empty, &["init", "-q"]);
    std::fs::write(empty.join("new.txt"), "x\n").unwrap();
    let mut app = app_with_panes(&empty, &empty);
    changes_now(&mut app, &empty);
    let changes = app.left.changes.as_ref().unwrap();
    assert!(!changes.history.is_shown() && !changes.history.is_reading());
    assert!(changes.history.commits.is_empty());
    let _ = std::fs::remove_dir_all(&empty);
}
