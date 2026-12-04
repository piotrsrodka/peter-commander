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
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 10)).unwrap();
    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
    assert_eq!(app.split_handle, Rect::default());
    assert_eq!(app.left_pane_area.width, 15);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 10)).unwrap();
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
    // F9 opens File, the first menu.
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
    assert_eq!(
        Columns::for_width(narrow as u16, u16::MAX, PaneView::default()).pad,
        0
    );
    assert_eq!(
        Columns::for_width(narrow as u16 + 1, u16::MAX, PaneView::default()).pad,
        1
    );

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
        let columns = Columns::for_width(inner, u16::MAX, PaneView::default());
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
        let columns = Columns::for_width(inner, u16::MAX, PaneView::default());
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

    // Ctrl+U: the picture goes over to the left side with the quick view.
    app.about_open = false;
    app.swap_panels();
    let on_the_left = |buf: &Buffer| {
        let red = Color::Rgb(200, 40, 40);
        (buf.area.top()..buf.area.bottom())
            .any(|y| (0..40).any(|x| buf[(x, y)].bg == red || buf[(x, y)].fg == red))
    };
    let start = std::time::Instant::now();
    loop {
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        if on_the_left(terminal.backend().buffer()) {
            break;
        }
        assert!(start.elapsed().as_secs() < 10, "picture never moved");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        !has_picture(terminal.backend().buffer()),
        "gone from the right"
    );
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
    let home = Some(Path::new("/home/piotr"));
    assert_eq!(
        command_prompt(cwd, 49, true, home),
        "/home/piotr/peter-commander> "
    );
    assert_eq!(command_prompt(cwd, 48, true, home), "peter-commander> ");
    assert_eq!(command_prompt(Path::new("/"), 40, true, home), "/> ");
    // The full path as it is, home included.
    assert_eq!(
        command_prompt(Path::new("/home/piotr"), 80, true, home),
        "/home/piotr> "
    );
}

#[test]
fn the_folder_name_prompt_shows_the_last_name_alone() {
    let home = Some(Path::new("/home/piotr"));
    let prompt = |dir: &str| command_prompt(Path::new(dir), 120, false, home);
    assert_eq!(prompt("/home/piotr/peter-commander"), "peter-commander> ");
    assert_eq!(prompt("/usr/share/doc"), "doc> ");
    assert_eq!(prompt("/"), "/> ");
    assert_eq!(prompt("/home/piotr"), "~> ");
    // Only home itself is `~`, not a folder of the same name elsewhere.
    assert_eq!(prompt("/mnt/piotr"), "piotr> ");
    assert_eq!(prompt("/home"), "home> ");
    assert_eq!(command_prompt(Path::new("/"), 120, false, None), "/> ");
    // Narrow, the same.
    assert_eq!(
        command_prompt(Path::new("/home/piotr"), 40, false, home),
        "~> "
    );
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
    app.command_line = crate::transfer::TextField::new("echo".to_string());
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
fn menu_bar_titles_pick_out_their_alt_letter() {
    let (mut app, dir) = short_screen_app("menu_hotkeys");
    // " File  Options  Command  Left  Right": each first letter's cell.
    let letters = [(2u16, 'F'), (8, 'O'), (17, 'C'), (26, 'L'), (32, 'R')];
    for classic_style in [true, false] {
        app.classic_style = classic_style;
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer();
        let (hotkey, plain) = if classic_style {
            (
                super::classic::MENU_BAR_HOTKEY_FG,
                super::classic::MENU_BAR_FG,
            )
        } else {
            (Color::Yellow, Color::Black)
        };
        for (x, letter) in letters {
            assert_eq!(buf[(x, 0)].symbol(), letter.to_string());
            assert_eq!(buf[(x, 0)].fg, hotkey, "{letter} classic={classic_style}");
            // The rest of the title is as before, on the same background.
            assert_eq!(
                buf[(x + 1, 0)].fg,
                plain,
                "{letter} classic={classic_style}"
            );
            assert_eq!(buf[(x, 0)].bg, buf[(x + 1, 0)].bg);
        }

        // The open title keeps its selected colours, the letter underlined.
        app.open_menu_at(1);
        let terminal = draw_app(&mut app);
        let buf = terminal.backend().buffer();
        let (o, p) = (&buf[(8, 0)], &buf[(9, 0)]);
        assert_eq!((o.fg, o.bg), (p.fg, p.bg));
        assert!(o.modifier.contains(Modifier::UNDERLINED));
        assert!(!p.modifier.contains(Modifier::UNDERLINED));
        // The others still have theirs.
        assert_eq!(buf[(2, 0)].fg, hotkey);
        app.close_menu();
    }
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
        assert_eq!(
            rows[0].trim_end(),
            "  File  Options  Command  Left  Right",
            "{rows:#?}"
        );
    }
    let rows = short_screen(&mut app, 10);
    assert!(
        rows[1].contains('\u{250c}'),
        "the dropdown's top: {rows:#?}"
    );
    assert!(rows[2].contains("Settings"), "{rows:#?}");
    assert!(app.menu_bar_tiles.iter().all(|(rect, _)| rect.y == 0));
    assert_eq!(app.menu_bar_tiles.len(), 5);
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
    app.command_line = crate::transfer::TextField::new("ls".to_string());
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

    // Typing brings it back over the panes' bottom row.
    app.command_line = crate::transfer::TextField::new("ls".to_string());
    let rows = short_screen(&mut app, 5);
    assert!(is_command_line(&rows[4]), "{rows:#?}");
    assert!(!rows[4].contains('\u{2514}'), "{rows:#?}");
    assert_eq!(app.pane_visible_lines, 3);
    // A quick search has its own box: with no status row to sit on, just
    // its line, on the pane's bottom border, the listing left in sight.
    app.command_line.clear();
    app.quick_search = Some("a".to_string());
    let rows = short_screen(&mut app, 5);
    assert!(!rows.iter().any(|row| is_command_line(row)), "{rows:#?}");
    assert!(rows[4].contains("\u{2561} Search: a"), "{rows:#?}");
    assert!(rows[2].contains("a.txt"), "{rows:#?}");
    assert_eq!(app.quick_search_box.height, 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Quick search's box, NC style: on the active pane's bottom edge near
/// its left end, in either pane, the command line left showing the prompt.
#[test]
fn quick_search_is_a_box_on_the_active_pane_s_bottom_edge() {
    let (mut app, dir) = short_screen_app("quick_search_box");
    app.quick_search = Some("a.t".to_string());
    let rows = short_screen(&mut app, 24);
    let pane = app.left_pane_area;
    let bottom = usize::from(pane.bottom() - 1);
    // The box's frame: its bottom on the pane's, from the third column.
    let top: Vec<char> = rows[bottom - 2].chars().collect();
    assert_eq!(top[2], '\u{2554}', "{rows:#?}");
    assert!(
        rows[bottom - 1].contains("\u{2551} Search: a.t "),
        "{rows:#?}"
    );
    let line: Vec<char> = rows[bottom - 1].chars().collect();
    assert_eq!(line[2], '\u{2551}', "{rows:#?}");
    let edge: Vec<char> = rows[bottom].chars().collect();
    assert_eq!(edge[0], '\u{2514}', "the pane's corner stays: {rows:#?}");
    assert_eq!(edge[2], '\u{255a}', "{rows:#?}");
    assert_eq!(app.quick_search_box.y, pane.bottom() - 3);
    assert_eq!(app.quick_search_box.x, pane.x + 2);
    assert!(app.quick_search_box.right() <= pane.right());
    // The command line shows the prompt as ever.
    assert!(is_command_line(&rows[22]), "{rows:#?}");
    assert!(!rows[22].contains("Search"), "{rows:#?}");

    // In the right pane, classic colours: there, in the dialogs' frame.
    app.active = Side::Right;
    app.classic_style = true;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
    let right = app.right_pane_area;
    assert_eq!(app.quick_search_box.x, right.x + 2);
    let buf = terminal.backend().buffer();
    let corner = &buf[(right.x + 2, right.bottom() - 3)];
    assert_eq!(corner.symbol(), "\u{2554}");
    assert_eq!(corner.fg, crate::ui::classic::DIALOG_BORDER_FG);

    // A long query shows its end; a narrow screen cuts the box to the pane.
    app.quick_search = Some("x".repeat(60));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 24)).unwrap();
    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
    let right = app.right_pane_area;
    let shown = app.quick_search_box;
    assert!(
        shown.width > 0 && shown.right() <= right.right(),
        "{shown:?} {right:?}"
    );
    let text = buffer_text(terminal.backend().buffer());
    let row = text.lines().nth(usize::from(shown.y + 1)).unwrap();
    assert!(row.contains("Search: \u{2026}x"), "{text}");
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
    for category in [0, 1, 3, 4] {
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
    let items = crate::menu::MENU_BAR[3].items;
    // Too short even without the lines: only the selection is left of
    // a menu with nothing enabled.
    let view = menu_view(items, |_| false, 3, 5);
    assert_eq!(view, [3]);
    let view = menu_view(items, |a| a != Action::Separator, 6, 100);
    assert_eq!(view, (0..items.len()).collect::<Vec<_>>());
    // 8: the separator after Time.
    assert_eq!(items[8], Action::Separator);
    let view = menu_view(items, |a| a != Action::Separator, 8, items.len() - 1);
    assert_eq!(view.len(), items.len() - 2, "the selected line stays");
    assert!(view.contains(&8));
}

#[test]
fn both_panes_drop_a_column_together() {
    // 31 and 32 cells inside: Date fits only the wider one alone.
    let narrow = Columns::for_width(31, 31, PaneView::default());
    let wide = Columns::for_width(32, 31, PaneView::default());
    assert_eq!((narrow.date, wide.date), (false, false));
    assert_eq!(wide.name, narrow.name + 1);
    assert!(Columns::for_width(32, u16::MAX, PaneView::default()).date);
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
        let mut transfer = Transfer::new(DialogKind::Copy, items.clone(), PathBuf::from("/dest"));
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
        let mut transfer = Transfer::new(DialogKind::Copy, items.clone(), PathBuf::from("/dest"));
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
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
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
    // Tab indents there, so the way out is what it tells.
    assert!(text.contains("Esc Close"), "{text}");
    assert!(!text.contains("Tab List"), "{text}");
    assert!(!text.contains("F1 Help"), "{text}");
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
        assert!(text.contains("Select All"), "{text}");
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
    assert!(text.contains("Select All"), "{text}");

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
    // Outside the editor, on Command (the third menu).
    app.open_menu_at(2);
    assert!(dropdown_text(&mut app).contains("Git Changes"));
    app.close_menu();
    app.run_action(Action::Edit).unwrap();
    assert!(app.editor.is_some());
    app.editor_key(
        crossterm::event::KeyCode::F(9),
        crossterm::event::KeyModifiers::NONE,
    )
    .unwrap();
    assert_eq!(app.menu_category, 0, "F9 opens File");
    let text = dropdown_text(&mut app);
    assert!(text.contains("Save") && text.contains("Close"), "{text}");
    assert!(!text.contains("Quit "), "Quit is under Command: {text}");
    assert!(
        !text.contains("Git Changes") && !text.contains("Invert Selection"),
        "{text}"
    );

    // And back: on the editor's Command (the fourth), then closed.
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
        ends_with_newline: false,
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

const LONG_TEXT: &str = "slowo slowo slowo slowo slowo slowo slowo slowo slowo slowo\n\tx\u{1b}\n";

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
fn the_editor_marks_the_bracket_at_the_cursor_and_its_partner() {
    let (mut app, dir) = editing_app("matching_bracket", "f(a)\nx\n");
    let cells = |app: &mut App| {
        let terminal = draw_app(app);
        let area = app.editor_text_area;
        let buf = terminal.backend().buffer();
        (0..4)
            .map(|x| buf[(area.x + x, area.y)].style())
            .collect::<Vec<_>>()
    };
    // Off a bracket: nothing marked.
    let row = cells(&mut app);
    assert!(
        row.iter().all(|style| style.bg == Some(Color::Reset)),
        "{row:?}"
    );
    // Just after `)`: it and its `(`, tinted and bold; the rest as ever.
    app.editor.as_mut().unwrap().go_to(1, 5);
    let row = cells(&mut app);
    for x in [1, 3] {
        assert_eq!(row[x].bg, Some(MATCHING_BRACKET_BG), "{row:?}");
        assert!(row[x].add_modifier.contains(Modifier::BOLD));
    }
    assert_eq!(row[0].bg, Some(Color::Reset));
    assert_eq!(row[2].bg, Some(Color::Reset));
    // On the cursor-line band, still the tint.
    app.line_numbers = true;
    let row = cells(&mut app);
    assert_eq!(row[1].bg, Some(MATCHING_BRACKET_BG));
    assert_eq!(row[0].bg, Some(CURRENT_LINE_BG));
    // The selection wins over it.
    app.line_numbers = false;
    let editor = app.editor.as_mut().unwrap();
    editor.click(0, 0, false);
    editor.click(0, 2, true);
    let row = cells(&mut app);
    assert_eq!(row[1].bg, Some(SELECTION_BG));
    // Classic: its own tint, on the blue.
    app.editor.as_mut().unwrap().go_to(1, 2);
    app.classic_style = true;
    let row = cells(&mut app);
    assert_eq!(row[1].bg, Some(classic::MATCHING_BRACKET_BG));
    assert_eq!(row[3].bg, Some(classic::MATCHING_BRACKET_BG));
    assert_eq!(row[2].bg, Some(classic::BG));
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
fn a_shaded_diff_gutter_keeps_the_line_colours_off_it() {
    let style = diff_line_style(crate::git_diff::LineClass::Note, false, Style::default());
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

/// Only what has the focus is highlighted: a switch, or one button — the
/// buttons plain while a switch has it, no switch while a button has it.
/// The box keeps its 80x24 layout either way.
#[test]
fn the_settings_highlight_only_the_focused_switch_or_button() {
    let (mut app, dir) = editing_app("settings_focus_highlight", "x\n");
    app.run_action(Action::Settings).unwrap();
    let pal = dialog_palette(app.classic_style);
    // Backgrounds of the Save and Cancel buttons and the first switch,
    // and the bottom border's line.
    let look = |app: &mut App| {
        let terminal = draw_app(app);
        let buf = terminal.backend().buffer();
        let text = buffer_text(buf);
        let lines: Vec<&str> = text.lines().collect();
        let bg = |label: &str| {
            let y = lines.iter().position(|l| l.contains(label)).unwrap();
            let x = lines[y][..lines[y].find(label).unwrap()].chars().count();
            buf[(x as u16, y as u16)].bg
        };
        let buttons = lines.iter().position(|l| l.contains("[ Save ]")).unwrap();
        assert!(lines[buttons].contains("[ Cancel ]"), "{text}");
        assert!(lines[buttons + 1].contains('\u{255d}'), "{text}");
        assert!(text.contains("Tab move"), "{text}");
        (bg("[ Save ]"), bg("[ Cancel ]"), bg("Full info"))
    };
    let focused = pal.button_default_bg;
    let (save, cancel, preset) = look(&mut app);
    assert_ne!(save, focused);
    assert_ne!(cancel, focused);
    assert_eq!(preset, pal.field_bg);
    app.settings_tab(true);
    let (save, cancel, preset) = look(&mut app);
    assert_eq!(save, focused);
    assert_ne!(cancel, focused);
    assert_ne!(preset, pal.field_bg);
    app.settings_tab(true);
    let (save, cancel, preset) = look(&mut app);
    assert_ne!(save, focused);
    assert_eq!(cancel, focused);
    assert_ne!(preset, pal.field_bg);
    app.settings_cancel();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The preset selected highlights its group with it, what it switches;
/// any other row selected is highlighted alone.
#[test]
fn the_selected_info_preset_highlights_its_group() {
    use crate::app::{INFO_PRESET_GROUP, SettingItem};
    let (mut app, dir) = editing_app("info_preset_highlight", "x\n");
    app.run_action(Action::Settings).unwrap();
    // The row's background at its first switch box.
    let highlighted = |app: &mut App| -> Vec<bool> {
        let terminal = draw_app(app);
        let buf = terminal.backend().buffer();
        let text = buffer_text(buf);
        let lines: Vec<&str> = text.lines().collect();
        let field_bg = |label: &str| {
            let y = lines.iter().position(|l| l.contains(label)).unwrap();
            let x = lines[y][..lines[y].find(label).unwrap()].chars().count();
            buf[(x as u16, y as u16)].bg
        };
        let preset = field_bg("Full info");
        let plain = field_bg("Classic NC colors");
        assert_ne!(preset, plain);
        SettingItem::ALL
            .iter()
            .map(|item| field_bg(item.sides()[0].0) == preset)
            .collect()
    };
    let rows = highlighted(&mut app);
    for (item, lit) in SettingItem::ALL.iter().zip(&rows) {
        let in_group = *item == SettingItem::InfoPreset
            || INFO_PRESET_GROUP.iter().any(|(member, _)| member == item);
        assert_eq!(*lit, in_group, "{item:?}");
    }
    // A member selected: only that row.
    app.settings_move_down();
    let terminal = draw_app(&mut app);
    let buf = terminal.backend().buffer();
    let text = buffer_text(buf);
    let lines: Vec<&str> = text.lines().collect();
    let bg = |label: &str| {
        let y = lines.iter().position(|l| l.contains(label)).unwrap();
        let x = lines[y][..lines[y].find(label).unwrap()].chars().count();
        buf[(x as u16, y as u16)].bg
    };
    assert_ne!(bg("Show column headers"), bg("Full info"));
    assert_eq!(bg("Full info"), bg("Show status bars"));
    assert_eq!(bg("Full info"), bg("Classic NC colors"));
    app.settings_cancel();
    std::fs::remove_dir_all(&dir).unwrap();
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
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 40)).unwrap();
    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    let lines: Vec<&str> = text.lines().collect();
    let preset = lines.iter().position(|l| l.contains("Full info")).unwrap();
    let last = lines
        .iter()
        .position(|l| l.contains("Regular editor view"))
        .unwrap();
    // Blank inside the box, whatever the panes show beside it.
    let blank = |l: &str| {
        l.trim_matches(['\u{2502}', ' '])
            .trim_matches(['\u{2551}', ' '])
            .is_empty()
    };
    // The preset's group right under it, with no blank between.
    assert_eq!(last, preset + 8, "{text}");
    assert!(blank(lines[preset - 1]) && blank(lines[last + 1]), "{text}");
    // Each group under a titled divider, a blank line on both sides.
    let appearance = lines
        .iter()
        .position(|l| l.contains(" Appearance "))
        .unwrap();
    assert_eq!(appearance, last + 2, "{text}");
    assert!(blank(lines[appearance + 1]), "{text}");
    assert!(
        lines[appearance + 2].contains("Classic NC colors"),
        "{text}"
    );
    let behaviour = lines
        .iter()
        .position(|l| l.contains(" Behaviour "))
        .unwrap();
    assert!(
        lines[behaviour - 2].contains("Numbers on a shade"),
        "{text}"
    );
    assert!(
        blank(lines[behaviour - 1]) && blank(lines[behaviour + 1]),
        "{text}"
    );
    assert!(lines[behaviour + 2].contains("Built-in preview"), "{text}");
    let wait = lines
        .iter()
        .position(|l| l.contains("Wait for Enter"))
        .unwrap();
    assert!(blank(lines[wait + 1]), "{text}");
    // The hint and the buttons each a section of their own.
    assert!(lines[wait + 2].contains("\u{255f}\u{2500}"), "{text}");
    assert!(lines[wait + 3].contains("Esc cancel"), "{text}");
    assert!(lines[wait + 4].contains("\u{255f}\u{2500}"), "{text}");
    assert!(lines[wait + 5].contains("[ Save ]"), "{text}");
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
    // The group under the preset, labels and switches in line with the
    // preset's.
    let group = [
        "Show column headers",
        "Show status bars",
        "Full path prompt",
        "Show git status",
        "Line numbers",
        "Git diff (+/-)",
        "Show hidden files",
        "Regular editor view",
    ];
    // In cells: a pane's border beside the box is more bytes than one.
    let column = |line: &str| line[..line.find("----").unwrap()].chars().count();
    for (n, name) in group.iter().enumerate() {
        let line = lines[preset + 1 + n];
        assert!(line.contains(name), "{name}\n{text}");
        // In cells, not bytes: the pane beside the box may hold a `…`.
        let at = |line: &str, label: &str| line[..line.find(label).unwrap()].chars().count();
        assert_eq!(at(line, name), at(lines[preset], "Full info"), "{text}");
        assert_eq!(column(line), column(lines[preset]), "{text}");
    }
    // Titled dividers teeing into the frame, each over its group, every
    // switch in one column.
    let mut at = preset + group.len();
    for item in &crate::app::SettingItem::ALL[1 + group.len()..] {
        at += 1;
        if let Some(title) = item.group_title() {
            let rule = lines[at];
            assert!(
                rule.contains(&format!("\u{2500} {title} \u{2500}")),
                "{text}"
            );
            assert!(
                rule.contains('\u{255f}') && rule.contains('\u{2562}'),
                "{text}"
            );
            at += 1;
        }
        let label = item.sides()[0].0;
        assert!(lines[at].contains(label), "{label}\n{text}");
        assert_eq!(column(lines[at]), column(lines[preset]), "{text}");
    }
    assert!(lines[at].contains("Return immediately"), "{text}");
    // 80x24: the hint written into the divider over the buttons.
    assert!(lines[at + 1].contains('\u{255f}'), "{text}");
    assert!(lines[at + 1].contains('\u{2562}'), "{text}");
    assert!(
        lines[at + 1].contains("\u{2500} \u{2191}/\u{2193}/Tab move")
            && lines[at + 1].contains("Esc cancel \u{2500}"),
        "{text}"
    );
    assert!(lines[at + 2].contains("[ Save ]"), "{text}");
    assert!(lines[at + 3].contains('\u{255d}'), "{text}");
    app.settings_cancel();
    assert!(app.request_goto_line());
    let text = buffer_text(draw_app(&mut app).backend().buffer());
    assert!(text.contains("Go to line"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// On a screen too short for every switch, the last ones give way; the
/// preset, the hint and the buttons stay, and a titled divider cut off
/// from its group goes with it.
#[test]
fn the_settings_on_a_short_screen_keep_the_top_and_the_buttons() {
    let (mut app, dir) = editing_app("settings_short", "x\n");
    app.run_action(Action::Settings).unwrap();
    // One row short of the whole box, and on down.
    let whole = crate::app::SettingItem::ALL.len() as u16 + 6;
    for height in 12..whole {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, height)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        let lines: Vec<&str> = text.lines().collect();
        assert!(text.contains("Full info"), "{text}");
        assert!(
            text.contains("Esc cancel") && text.contains("[ Save ]"),
            "{text}"
        );
        assert!(!text.contains("Wait for Enter"), "{text}");
        // The last switch shown sits right over the hint's divider.
        let hint = lines.iter().position(|l| l.contains("Esc cancel")).unwrap();
        assert!(lines[hint].contains('\u{255f}'), "{height}\n{text}");
        assert!(lines[hint - 1].contains("----"), "{height}\n{text}");
        assert!(lines[hint + 1].contains("[ Save ]"), "{height}\n{text}");
    }
    app.settings_cancel();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_readable_diff_has_coloured_text_and_no_marks() {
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
    // Added lines in green text, as git shows them; no band behind.
    let terminal = draw_app(&mut app);
    let buf = terminal.backend().buffer();
    let y = RIGHT_INSIDE.y + 1;
    assert_eq!(buf[(RIGHT_INSIDE.x, y)].fg, Color::Green);
    for x in [RIGHT_INSIDE.x, RIGHT_INSIDE.right() - 1] {
        assert_eq!(buf[(x, y)].bg, Color::Reset, "{x},{y}");
    }
    // Line numbers: the new file's only (an untracked file has no old
    // lines), blank by the separator and a wrapped line's further rows.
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
    assert_ne!(buf[(RIGHT_INSIDE.x, y)].fg, Color::Green);
    assert_eq!(buf[(RIGHT_INSIDE.x + 4, y)].fg, Color::Green);
    // Shaded: the shade down the gutter to the bottom, the text where it
    // was.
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
    assert_eq!(buf[(RIGHT_INSIDE.x + 4, y)].bg, Color::Reset);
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
    // Both views: coloured text, no band.
    let style = |class| diff_line_style(class, false, Style::default());
    assert_eq!(style(LineClass::Added).bg, None);
    assert_eq!(style(LineClass::Added).fg, Some(Color::Green));
    assert_eq!(style(LineClass::Removed).bg, None);
    assert_eq!(style(LineClass::Removed).fg, Some(Color::Red));
    assert_eq!(style(LineClass::Separator).fg, Some(Color::Cyan));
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
        let block = titled_with_label(Block::default().borders(Borders::ALL), path, label, width);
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
    assert!(buffer_text(draw_app(&mut app).backend().buffer()).contains("Esc Done"));

    // The list's (as after a click on it). The editor's frame and selection dim, no cursor
    // of its own, and the F-key bar is the usual one.
    app.toggle_editor_focus();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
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
    assert!(!text.contains("Esc Done"), "{text}");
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
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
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
fn the_changes_view_shows_its_branch_in_yellow_and_its_marker_plain() {
    use ratatui::backend::TestBackend;
    let dir = std::env::temp_dir().join("pc_ui_changes_branch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut status = crate::git::parse_status(GIT_SAMPLE);
    status.root = dir.join("myrepo");
    let mut pane = Pane::new(dir.clone(), false).unwrap();
    pane.git.set_view(&dir, status, "");
    pane.open_changes();
    for (classic_style, is_active) in [(false, true), (false, false), (true, true), (true, false)] {
        let look = PaneLook {
            classic_style,
            show_totals: true,
            show_headers: true,
            show_git: true,
            columns_width: u16::MAX,
        };
        let mut terminal = ratatui::Terminal::new(TestBackend::new(50, 10)).unwrap();
        let mut state = ListState::default();
        terminal
            .draw(|frame| {
                draw_pane(frame, frame.area(), &pane, is_active, &mut state, look);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let text = buffer_text(&buf);
        let lines: Vec<&str> = text.lines().collect();
        let yellow = if classic_style {
            super::classic::MENU_BAR_HOTKEY_FG
        } else {
            Color::Yellow
        };
        let find = |row: usize, what: &str| {
            let at = lines[row]
                .find(what)
                .unwrap_or_else(|| panic!("{what}: {text}"));
            lines[row][..at].chars().count() as u16
        };
        let border = buf[(0, 0)].style();
        let plain = |x: u16| {
            let cell = &buf[(x, 0)];
            assert_eq!(
                (cell.fg, cell.modifier),
                (border.fg.unwrap(), border.add_modifier),
                "{classic_style} {is_active} {x}: {text}"
            );
        };
        // Title: the name plain, the branch (with its count) bold yellow.
        plain(find(0, "myrepo (master \u{2191}2)"));
        let branch = find(0, "master");
        for x in branch..branch + "master \u{2191}2".chars().count() as u16 {
            let cell = &buf[(x, 0)];
            assert_eq!(cell.fg, yellow, "{classic_style} {x}: {text}");
            assert!(cell.modifier.contains(Modifier::BOLD));
        }
        plain(branch + 9);
        // The marker as the border around it, not picked out.
        let marker = find(0, "[Git Changes]");
        for x in marker..marker + "[Git Changes]".len() as u16 {
            plain(x);
        }
        // The status row's branch as on the listing's.
        let row = lines.len() - 2;
        let branch = find(row, "master");
        assert_eq!(buf[(branch, row as u16)].fg, yellow, "{text}");
        assert!(buf[(branch, row as u16)].modifier.contains(Modifier::BOLD));
        let counts = find(row, "1 modified");
        assert_ne!(buf[(counts, row as u16)].fg, yellow, "{text}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_changes_title_keeps_what_s_left_of_the_branch_yellow() {
    let style = super::branch_style(false);
    let spans = |line: Line| -> Vec<(String, bool)> {
        line.spans
            .into_iter()
            .map(|span| (span.content.into_owned(), span.style == style))
            .collect()
    };
    assert_eq!(
        spans(super::branch_title_line(
            "repo (main \u{2191}1)",
            Some("main \u{2191}1"),
            style
        )),
        [
            ("repo (".to_string(), false),
            ("main \u{2191}1".to_string(), true),
            (")".to_string(), false)
        ]
    );
    assert_eq!(
        spans(super::branch_title_line(
            "\u{2026}ain)",
            Some("main"),
            style
        )),
        [
            ("\u{2026}".to_string(), false),
            ("ain".to_string(), true),
            (")".to_string(), false)
        ]
    );
    assert_eq!(
        spans(super::branch_title_line("repo", None, style)),
        [("repo".to_string(), false)]
    );
}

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
fn relative_dates_are_worded_as_git_words_them() {
    let now = 1_800_000_000;
    let ago = |secs: i64| relative_date(now, now - secs);
    assert_eq!(ago(0), "just now");
    assert_eq!(ago(59), "just now");
    assert_eq!(ago(-3600), "just now", "a date ahead of the clock");
    assert_eq!(ago(60), "1 minute ago");
    assert_eq!(ago(45 * 60), "45 minutes ago");
    assert_eq!(ago(2 * 3600), "2 hours ago");
    assert_eq!(ago(3600 + 1800 - 1), "90 minutes ago");
    assert_eq!(ago(30 * 3600), "30 hours ago");
    assert_eq!(ago(3 * 86_400), "3 days ago");
    assert_eq!(ago(86_400 * 2), "2 days ago");
    assert_eq!(ago(20 * 86_400), "3 weeks ago");
    assert_eq!(ago(100 * 86_400), "3 months ago");
    assert_eq!(ago(365 * 86_400), "1 year ago");
    assert_eq!(ago(3 * 365 * 86_400), "3 years ago");
}

#[test]
fn history_is_listed_last_with_dates_and_its_commits_entered_as_unpushed_ones() {
    use crate::git::{Commit, HistoryCommit};
    use ratatui::backend::TestBackend;
    let dir = std::env::temp_dir().join("pc_ui_history");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let commit = |short: &str, subject: &str| Commit {
        hash: format!("{short}0000"),
        short: short.into(),
        parent: Some("p".into()),
        subject: subject.into(),
    };
    let mut status = crate::git::parse_status(
        b"# branch.oid abc\0# branch.head master\0# branch.upstream origin/master\0\
# branch.ab +1 -0\0",
    );
    status.root = dir.join("myrepo");
    status.unpushed = vec![commit("d1cd579", "Unpushed one")];
    status.head_oid = None;
    let mut pane = Pane::new(dir.clone(), false).unwrap();
    pane.git.set_view(&dir, status.clone(), "");
    pane.open_changes();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let old = |short: &str, subject: &str, days: i64| HistoryCommit {
        commit: commit(short, subject),
        time: now - days * 86_400,
    };
    status.head_oid = Some("abc".into());
    let changes = pane.changes.as_mut().unwrap();
    changes.set_history(
        &status,
        vec![
            old("8c6c905", "Pushed one", 3),
            old("1234567", "A much longer subject that gets cut short", 400),
        ],
        false,
    );
    let look = PaneLook {
        classic_style: false,
        show_totals: true,
        show_headers: true,
        show_git: true,
        columns_width: u16::MAX,
    };
    let draw = |pane: &Pane| {
        let mut terminal = ratatui::Terminal::new(TestBackend::new(50, 10)).unwrap();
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
    assert!(lines[1].starts_with("\u{2502} Unpushed (1)"), "{text}");
    assert!(lines[2].contains("d1cd579 Unpushed one"), "{text}");
    // `+`: there's more to read.
    assert!(lines[3].starts_with("\u{2502} History (2+)"), "{text}");
    // The date at the right, the subject cut before it.
    assert!(
        lines[4].starts_with("\u{2502} \u{25b8} 8c6c905 Pushed one "),
        "{text}"
    );
    assert!(lines[4].ends_with("3 days ago \u{2502}"), "{text}");
    assert!(
        lines[5].contains("1234567 A much longer subject th\u{2026} "),
        "{text}"
    );
    assert!(lines[5].ends_with("1 year ago \u{2502}"), "{text}");
    assert_eq!(pane.changes.as_ref().unwrap().shown_height.get(), 6);

    // The cursor goes on into it, and a History commit is entered as an
    // unpushed one is.
    pane.move_to_bottom();
    let changes = pane.changes.as_mut().unwrap();
    assert_eq!(changes.selected, 2);
    assert_eq!(changes.selected_commit().unwrap().short, "1234567");
    assert!(changes.enter_commit(&dir));
    let view = changes.commit.as_ref().unwrap();
    assert!(view.from_history);
    assert_eq!(view.commit.short, "1234567");
    changes.leave_commit();
    assert_eq!(changes.selected, 2);

    // All read: the count without `+`.
    changes.set_history(&status, vec![old("8c6c905", "Pushed one", 3)], true);
    assert!(draw(&pane).contains("History (1)"));
    // Nothing changed or unpushed: said so, above History.
    pane.changes.as_mut().unwrap().commits.clear();
    let text = draw(&pane);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[1].starts_with("\u{2502} No changes"), "{text}");
    assert!(lines[2].starts_with("\u{2502} History (1)"), "{text}");
    // No commits at all: no History.
    status.head_oid = None;
    let changes = pane.changes.as_mut().unwrap();
    changes.set_history(&status, Vec::new(), true);
    assert!(!draw(&pane).contains("History"));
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
    // No History read here: there's no repo for git to read it from.
    status.head_oid = None;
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
    assert_eq!(
        marker_x,
        Columns::for_width(inner, u16::MAX, PaneView::default()).name,
        "{a}"
    );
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
    // The branch in NC's bold yellow, the counts in plain text.
    let (row, counts_y) = row_with(&buf, status);
    let x = row.chars().position(|c| c == 'm').unwrap() as u16;
    assert_eq!(buf[(x, counts_y)].fg, Color::Yellow);
    assert!(buf[(x, counts_y)].modifier.contains(Modifier::BOLD));
    let x = row
        .find("1 modified")
        .map(|at| row[..at].chars().count())
        .unwrap() as u16;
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
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(70, 8)).unwrap();
    let mut state = ListState::default();
    terminal
        .draw(|frame| {
            draw_pane(frame, frame.area(), &pane, true, &mut state, look);
        })
        .unwrap();
    let text = buffer_text(terminal.backend().buffer());
    let entry = &pane.entries[1];
    let columns = Columns::for_width(68, u16::MAX, PaneView::default());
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

/// The quick view of the diff of `main.rs`, a new file (untracked)
/// holding `RUST_TEXT`, in the Changes view: readable, syntax colours on.
fn previewing_rust_diff(name: &str) -> (App, PathBuf) {
    let (mut app, dir) = editing_app(name, "");
    app.editor = None;
    app.syntax_highlight = true;
    app.wrap_lines = false;
    std::fs::write(dir.join("main.rs"), RUST_TEXT).unwrap();
    let mut status = crate::git::parse_status(b"# branch.oid abc\0? main.rs\0");
    status.root = dir.clone();
    app.left.git.set_view(&dir, status, "");
    app.run_action(Action::GitChanges).unwrap();
    app.quick_view = true;
    app.left.readable_diff = true;
    let changes = app.left.changes.as_mut().unwrap();
    changes.selected = changes
        .rows
        .iter()
        .position(|row| row.path == "main.rs")
        .unwrap();
    (app, dir)
}

/// The quick view of the diff of `main.rs` in a real repo: `RUST_TEXT`
/// committed, its second line changed since, so the diff has lines left
/// as they were around the change. In the Changes view: readable, syntax
/// colours on. `None` without git.
fn previewing_rust_change(name: &str) -> Option<(App, PathBuf)> {
    use crate::git::test_repo::{commit_all, git, has_git};
    if !has_git() {
        return None;
    }
    let (mut app, dir) = editing_app(name, "");
    app.editor = None;
    app.syntax_highlight = true;
    app.wrap_lines = false;
    git(&dir, &["init", "-q"]);
    // Byte for byte as written, on Windows too.
    git(&dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.join("main.rs"), RUST_TEXT).unwrap();
    commit_all(&dir, "first");
    std::fs::write(
        dir.join("main.rs"),
        RUST_TEXT.replace("\"kot\"", "\"pies\""),
    )
    .unwrap();
    let fresh = crate::git::query(&dir).expect("a repo");
    app.left
        .git
        .set_view(&dir, (*fresh.status).clone(), &fresh.prefix);
    app.run_action(Action::GitChanges).unwrap();
    app.quick_view = true;
    app.left.readable_diff = true;
    let changes = app.left.changes.as_mut().unwrap();
    changes.selected = changes
        .rows
        .iter()
        .position(|row| row.path == "main.rs")
        .unwrap();
    Some((app, dir))
}

/// Added lines are all green, in both views: no syntax colours, nothing
/// behind them.
#[cfg(feature = "syntax")]
#[test]
fn added_lines_stay_green_without_syntax_colours() {
    let (mut app, dir) = previewing_rust_diff("diff_syntax_added");
    let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
    let buf = settled_colours(&mut app);
    let rows = rows_in(&mut app, RIGHT_INSIDE);
    assert_eq!(rows[1], "fn main() {", "{rows:?}");
    assert_eq!(buf[(x, y)].fg, Color::Cyan, "the separator as it was");
    for (col, row) in [(0, 1), (3, 1), (4, 2), (12, 2), (19, 2)] {
        let cell = &buf[(x + col, y + row)];
        assert_eq!(
            (cell.fg, cell.bg),
            (Color::Green, Color::Reset),
            "{col},{row}"
        );
        assert!(cell.modifier.is_empty(), "{col},{row}");
    }
    assert_eq!(buf[(RIGHT_INSIDE.right() - 1, y + 1)].bg, Color::Reset);
    // Git's view: the marks green too, the code after them as well.
    assert!(app.toggle_diff_view());
    let buf = settled_colours(&mut app);
    let rows = rows_in(&mut app, RIGHT_INSIDE);
    assert_eq!(rows[2], "+fn main() {", "{rows:?}");
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD), "header");
    assert_eq!(buf[(x, y + 1)].fg, Color::Cyan, "hunk");
    for (col, row) in [(0, 2), (1, 2), (4, 2), (0, 3), (5, 3), (20, 3)] {
        let cell = &buf[(x + col, y + row)];
        assert_eq!(
            (cell.fg, cell.bg),
            (Color::Green, Color::Reset),
            "{col},{row}"
        );
        assert!(cell.modifier.is_empty(), "{col},{row}");
    }
    assert!(!crate::preview::diff_colours_pending());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The lines left as they were get the code's colours; the changed ones
/// stay all red and green.
#[cfg(feature = "syntax")]
#[test]
fn a_diffs_unchanged_lines_get_syntax_colours() {
    let Some((mut app, dir)) = previewing_rust_change("diff_syntax_context") else {
        return;
    };
    let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
    let buf = settled_colours(&mut app);
    let rows = rows_in(&mut app, RIGHT_INSIDE);
    assert_eq!(
        rows[1..5],
        [
            "fn main() {",
            "    let s = \"kot\"; // kot",
            "    let s = \"pies\"; // kot",
            "}"
        ],
        "{rows:?}"
    );
    let cell = &buf[(x, y + 1)];
    assert_eq!((cell.fg, cell.bg), (Color::Yellow, Color::Reset), "fn");
    assert!(
        buf[(x + 3, y + 1)].modifier.contains(Modifier::BOLD),
        "main"
    );
    for (col, row, fg) in [
        (4, 2, Color::Red),
        (12, 2, Color::Red),
        (4, 3, Color::Green),
    ] {
        let cell = &buf[(x + col, y + row)];
        assert_eq!((cell.fg, cell.bg), (fg, Color::Reset), "{col},{row}");
        assert!(cell.modifier.is_empty(), "{col},{row}");
    }
    // Git's view: the same, after the marks.
    assert!(app.toggle_diff_view());
    let buf = settled_colours(&mut app);
    let rows = rows_in(&mut app, RIGHT_INSIDE);
    assert_eq!(rows[5], " fn main() {", "{rows:?}");
    assert_eq!(buf[(x + 1, y + 5)].fg, Color::Yellow, "fn");
    assert_eq!(rows[6], "-    let s = \"kot\"; // kot", "{rows:?}");
    for (col, row, fg) in [
        (0, 6, Color::Red),
        (5, 6, Color::Red),
        (0, 7, Color::Green),
        (5, 7, Color::Green),
    ] {
        let cell = &buf[(x + col, y + row)];
        assert_eq!((cell.fg, cell.bg), (fg, Color::Reset), "{col},{row}");
        assert!(cell.modifier.is_empty(), "{col},{row}");
    }
    assert!(!crate::preview::diff_colours_pending());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A diff's colours being worked out never keep the main loop busy for
/// good: done, they're no longer pending with nothing drawn to ask for
/// them; and closing the quick view drops them.
#[test]
fn a_diffs_colours_settle_without_being_drawn() {
    let wait = |app: &App| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.reading_in_background() {
            assert!(std::time::Instant::now() < deadline, "still pending");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let (mut app, dir) = previewing_rust_diff("diff_syntax_settles");
    // Drawn till the diff itself is there, which starts the colours.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while crate::preview::is_loading() || rows_in(&mut app, RIGHT_INSIDE)[1] != "fn main() {" {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    wait(&app);
    // Closed while they're coming: dropped.
    crate::preview::forget_diff_colours();
    draw_app(&mut app);
    app.quick_view = false;
    app.sync_preview_scroll();
    assert!(!crate::preview::diff_colours_pending());
    wait(&app);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_diff_is_plain_with_syntax_colours_off() {
    let Some((mut app, dir)) = previewing_rust_change("diff_syntax_off") else {
        return;
    };
    app.syntax_highlight = false;
    let (x, y) = (RIGHT_INSIDE.x, RIGHT_INSIDE.y);
    let buf = settled_colours(&mut app);
    assert_eq!(rows_in(&mut app, RIGHT_INSIDE)[1], "fn main() {");
    // Unchanged lines in the text's colour, changed ones red and green.
    for (col, row, fg) in [
        (0, 1, Color::Reset),
        (3, 1, Color::Reset),
        (4, 2, Color::Red),
        (12, 2, Color::Red),
        (4, 3, Color::Green),
        (0, 4, Color::Reset),
    ] {
        let cell = &buf[(x + col, y + row)];
        assert_eq!((cell.fg, cell.bg), (fg, Color::Reset), "{col},{row}");
        assert!(cell.modifier.is_empty(), "{col},{row}");
    }
    assert!(app.toggle_diff_view());
    let buf = settled_colours(&mut app);
    for (col, row, fg) in [
        (1, 5, Color::Reset),
        (0, 6, Color::Red),
        (5, 7, Color::Green),
    ] {
        let cell = &buf[(x + col, y + row)];
        assert_eq!((cell.fg, cell.bg), (fg, Color::Reset), "{col},{row}");
        assert!(cell.modifier.is_empty(), "{col},{row}");
    }
    assert!(!crate::preview::diff_colours_pending());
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

/// A changed binary file shows as hex, "modified (binary)" on the status
/// bar; a changed text file's title names its view — the diff's, then the
/// file's own once F3 has gone on to its text.
#[test]
fn a_changed_file_says_what_the_quick_view_shows_of_it() {
    let dir = std::env::temp_dir().join("pc_ui_changed_views");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(dir.join("b.bin"), b"\0\x01\x02\x03").unwrap();
    let mut app = App::new().unwrap();
    app.left = Pane::new(dir.clone(), false).unwrap();
    app.right = Pane::new(dir.clone(), false).unwrap();
    app.active = Side::Left;
    let mut status = crate::git::parse_status(
        b"# branch.oid abc\0# branch.head main\0\
1 .M N... 1 1 1 a a a.txt\0\
1 .M N... 1 1 1 a a b.bin\0",
    );
    status.root = dir.clone();
    app.left.git.set_view(&dir, status, "");
    let select = |app: &mut App, name: &str| {
        app.left.selected = app
            .left
            .entries
            .iter()
            .position(|entry| entry.name == name)
            .unwrap();
        app.sync_preview_scroll();
    };
    app.quick_view = true;
    app.preview_focus = true;

    select(&mut app, "b.bin");
    let text = buffer_text(draw_app(&mut app).backend().buffer());
    assert!(text.contains("modified (binary)"), "{text}");
    assert!(text.contains("Hex"), "{text}");

    select(&mut app, "a.txt");
    let text = buffer_text(draw_app(&mut app).backend().buffer());
    assert!(text.contains("Diff with HEAD"), "{text}");
    assert!(!text.contains("modified (binary)"), "{text}");
    assert!(app.press_preview_fn_key(Some(Action::View)));
    let text = buffer_text(draw_app(&mut app).backend().buffer());
    assert!(!text.contains("Diff with HEAD"), "{text}");
    assert!(text.contains("Preview"), "{text}");
    assert!(text.contains("2 lines"), "the file's own status: {text}");
    // Best effort: on Windows the preview's reader may still hold the file.
    let _ = std::fs::remove_dir_all(&dir);
}

/// The left pane's row `row` of `rows`, as words, column lines left out.
fn left_pane_words(rows: &[String], row: usize) -> Vec<String> {
    rows[row]
        .chars()
        .skip(1)
        .take(38)
        .collect::<String>()
        .split(|c: char| c.is_whitespace() || c == '\u{2502}')
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// Left/Right > Brief lists the names alone, in one column; Full shows
/// the Size, Date and Time columns that are switched on, the name taking
/// the room of those that aren't. The status row keeps the cursor's
/// size and date either way.
#[test]
fn brief_shows_names_only_and_full_only_the_columns_switched_on() {
    let (mut app, dir) = short_screen_app("pane_views");
    app.left.select_name("a.txt");
    let header = |app: &mut App| left_pane_words(&short_screen(app, 24), 2);
    assert_eq!(
        header(&mut app),
        ["Name", "\u{2191}", "Size", "Date", "Time"]
    );

    app.left.view.brief = true;
    let rows = short_screen(&mut app, 24);
    assert_eq!(left_pane_words(&rows, 2), ["Name", "\u{2191}"]);
    // No column lines in the listing, and a.txt's row is its name.
    assert!(
        rows[4]
            .chars()
            .take(40)
            .filter(|&c| c == '\u{2502}')
            .count()
            == 2
    );
    assert_eq!(left_pane_words(&rows, 4), ["a.txt"]);
    // The status row still says how big it is.
    assert!(
        rows.iter().skip(5).any(|row| {
            left_pane_words(std::slice::from_ref(row), 0).starts_with(&["a.txt".into(), "1".into()])
        }),
        "{rows:#?}"
    );
    // The other pane as it was.
    assert!(
        rows[2]
            .chars()
            .skip(40)
            .collect::<String>()
            .contains("Size")
    );

    app.left.view.brief = false;
    app.left.view.size = false;
    assert_eq!(header(&mut app), ["Name", "\u{2191}", "Date", "Time"]);
    app.left.view.size = true;
    app.left.view.date = false;
    assert_eq!(header(&mut app), ["Name", "\u{2191}", "Size", "Time"]);
    app.left.view.date = true;
    app.left.view.time = false;
    assert_eq!(header(&mut app), ["Name", "\u{2191}", "Size", "Date"]);
    // All three off: the name alone, as Brief.
    app.left.view.size = false;
    app.left.view.date = false;
    assert_eq!(header(&mut app), ["Name", "\u{2191}"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Hidden columns and the narrow-pane dropping go together: a pane too
/// narrow for Time and Date still drops them, and with Size switched off
/// the room it leaves goes to the columns that are on.
#[test]
fn hidden_columns_leave_their_room_to_the_others() {
    let no_size = PaneView {
        size: false,
        ..PaneView::default()
    };
    // 31 cells: all four don't fit, so Time and Date go; without Size,
    // Date and Time fit.
    let all = Columns::for_width(31, u16::MAX, PaneView::default());
    assert!(all.size && !all.date && !all.time);
    let columns = Columns::for_width(31, u16::MAX, no_size);
    assert!(!columns.size && columns.date && columns.time);
    let brief = Columns::for_width(
        31,
        u16::MAX,
        PaneView {
            brief: true,
            ..PaneView::default()
        },
    );
    assert_eq!(
        (brief.name, brief.size, brief.date, brief.time),
        (31, false, false, false)
    );
}

/// Sorted by type, the Name header says so ("Type ↑", "Type ↓").
#[test]
fn the_name_header_shows_a_sort_by_type() {
    let (mut app, dir) = short_screen_app("header_type");
    app.left.apply_sort(SortKey::Extension, false).unwrap();
    let rows = short_screen(&mut app, 24);
    assert_eq!(
        left_pane_words(&rows, 2),
        ["Type", "\u{2191}", "Size", "Date", "Time"]
    );
    app.left.apply_sort(SortKey::Extension, true).unwrap();
    let rows = short_screen(&mut app, 24);
    assert_eq!(left_pane_words(&rows, 2)[..2], ["Type", "\u{2193}"]);
    // A click on it turns that sort around.
    let (_, key) = app.pane_hits(Side::Left).headers[0];
    assert_eq!(key, SortKey::Extension);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The command line's row on a `width`-column screen: its text, and the
/// column of the reversed cell (the cursor), if any.
fn command_line_cursor(app: &mut App, width: u16) -> (String, Option<u16>) {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
    let buf = terminal.backend().buffer();
    let y = 22;
    let text = (0..width)
        .map(|x| buf[(x, y)].symbol().to_string())
        .collect();
    let cursor = (0..width).find(|&x| buf[(x, y)].modifier.contains(Modifier::REVERSED));
    (text, cursor)
}

#[test]
fn the_command_line_follows_the_prompts_width_in_both_modes() {
    let (mut app, dir) = short_screen_app("command_line_prompt_mode");
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let full = dir.to_string_lossy().to_string();
    app.command_line = crate::transfer::TextField::new("echo hi".to_string());
    let mut hits = Vec::new();
    for (full_path, shown) in [(false, &name), (true, &full)] {
        app.full_path_prompt = full_path;
        let prompt = format!(" {shown}> ");
        let text_x = prompt.chars().count() as u16;
        let (row, cursor) = command_line_cursor(&mut app, 120);
        assert!(row.starts_with(&format!("{prompt}echo hi")), "{row:?}");
        assert_eq!(cursor, Some(text_x + 7), "{row:?}");
        let (area, start) = app.command_line_hit.expect("typed text drawn");
        assert_eq!((area.x, start), (text_x, 0), "{row:?}");
        hits.push(area.x);
    }
    assert!(hits[1] > hits[0]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_command_line_shows_its_cursor_and_scrolls_to_keep_it() {
    let (mut app, dir) = short_screen_app("command_line_cursor");
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let prompt = format!(" {name}> ");
    let text_x = prompt.chars().count() as u16;

    // Nothing typed: no cursor, as before.
    let (row, cursor) = command_line_cursor(&mut app, 48);
    assert!(row.starts_with(&prompt), "{row:?}");
    assert_eq!(cursor, None);

    app.command_line = crate::transfer::TextField::new("echo hi".to_string());
    let (row, cursor) = command_line_cursor(&mut app, 48);
    assert!(row.starts_with(&format!("{prompt}echo hi")), "{row:?}");
    assert_eq!(cursor, Some(text_x + 7), "after the last character");
    app.command_line.move_home();
    app.command_line.move_right();
    assert_eq!(command_line_cursor(&mut app, 48).1, Some(text_x + 1));

    // Longer than the room left: scrolled, the cursor still in view.
    let room = 48 - text_x as usize;
    let long: String = (0..room * 2)
        .map(|n| char::from(b'a' + (n % 26) as u8))
        .collect();
    app.command_line = crate::transfer::TextField::new(long.clone());
    let (row, cursor) = command_line_cursor(&mut app, 48);
    let cursor = cursor.expect("cursor shown");
    assert!(cursor < 48 && cursor >= text_x, "{row:?}");
    assert!(cursor >= 46, "the end's cell, at the row's end: {row:?}");
    assert!(row[prompt.len()..].starts_with('…'), "{row:?}");
    let shown_end: String = long
        .chars()
        .rev()
        .take(5)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert!(row.trim_end().ends_with(&shown_end), "{row:?}");
    let (_, start) = app.command_line_hit.unwrap();
    assert!(start > 0);

    // Back at the start: no scroll, an ellipsis at the end instead.
    app.command_line.move_home();
    let (row, cursor) = command_line_cursor(&mut app, 48);
    assert_eq!(cursor, Some(text_x));
    assert!(row.starts_with(&format!("{prompt}abc")), "{row:?}");
    assert!(row.trim_end().ends_with('…'), "{row:?}");

    // The keyboard elsewhere: no cursor drawn.
    app.menu_open = true;
    assert_eq!(command_line_cursor(&mut app, 48).1, None);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn git_request(
    op: crate::git_remote::Op,
    question: &[&str],
    button: &'static str,
) -> crate::git_remote::Request {
    crate::git_remote::Request {
        op,
        dir: std::env::temp_dir(),
        args: Vec::new(),
        question: question.iter().map(|line| line.to_string()).collect(),
        button,
        pushed: String::new(),
    }
}

#[test]
fn git_commit_asks_for_the_message_in_the_nc_frame_and_shows_commit_while_it_runs() {
    let mut app = App::new().unwrap();
    let mut field = crate::transfer::TextField::new(String::new());
    for c in "Fix the thing".chars() {
        field.insert(c);
    }
    app.dialog = Dialog::GitCommit(crate::app::GitCommitDialog {
        prep: crate::git_remote::CommitPrep {
            dir: std::env::temp_dir(),
            staged: 3,
            branch: Some("master".to_string()),
        },
        field,
        editing: true,
    });
    let terminal = draw_app(&mut app);
    let text = buffer_text(terminal.backend().buffer());
    let top = text
        .lines()
        .find(|line| line.contains('\u{2554}'))
        .unwrap_or_else(|| panic!("no double frame: {text}"));
    assert!(top.contains("Git Commit"), "{top}");
    assert!(text.contains("Commit 3 staged files on master"), "{text}");
    assert!(text.contains("Fix the thing"), "{text}");
    assert!(
        text.contains("Commit ") && text.contains("Cancel"),
        "{text}"
    );
    for hit in [
        crate::app::DialogHit::Field,
        crate::app::DialogHit::Button(0),
        crate::app::DialogHit::Button(1),
    ] {
        assert!(
            app.dialog_tiles.iter().any(|(_, h)| *h == hit),
            "{hit:?} clickable"
        );
    }

    app.dialog = Dialog::None;
    for (op, sign) in [
        (crate::git_remote::Op::Commit, "Commit\u{2026}"),
        (crate::git_remote::Op::Fetch, "Fetch\u{2026}"),
    ] {
        app.git_op = Some(crate::app::GitOp::running(git_request(op, &[], "")));
        let terminal = draw_app(&mut app);
        let text = buffer_text(terminal.backend().buffer());
        let top = text.lines().next().unwrap();
        assert!(top.trim_end().ends_with(sign), "{top}");
        app.git_op = None;
    }
}

#[test]
fn git_push_asks_in_the_nc_frame_and_shows_push_on_the_menu_bar_while_it_runs() {
    let mut app = App::new().unwrap();
    app.dialog = Dialog::ConfirmGit(git_request(
        crate::git_remote::Op::Push,
        &["Push 3 commits to origin/master?"],
        "Push",
    ));
    let terminal = draw_app(&mut app);
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("Git Push"), "{text}");
    assert!(text.contains("Push 3 commits to origin/master?"), "{text}");
    assert!(text.contains("Cancel"), "{text}");
    assert!(
        app.dialog_tiles
            .iter()
            .any(|(_, hit)| *hit == crate::app::DialogHit::Button(1)),
        "both buttons clickable"
    );

    app.dialog = Dialog::None;
    app.git_op = Some(crate::app::GitOp::running(git_request(
        crate::git_remote::Op::Pull,
        &[],
        "Pull",
    )));
    let terminal = draw_app(&mut app);
    let text = buffer_text(terminal.backend().buffer());
    let top = text.lines().next().unwrap();
    assert!(top.trim_end().ends_with("Pull\u{2026}"), "{top}");
    assert!(app.menu_bar_free.right() < 80, "the readout isn't free");
    app.git_op = None;
}

/// An editor with a title of its own (Rename Selected's list) shows it in
/// place of the path, cut at the right when it doesn't fit.
#[test]
fn an_editor_title_of_its_own_reads_from_the_left() {
    let (mut app, dir) = short_screen_app("editor_own_title");
    let mut editor = Editor::open(&dir.join("a.txt")).unwrap();
    editor.title = Some("Rename 2 items: one name per line, Ctrl+S then Esc".to_string());
    editor.full_screen = true;
    app.editor = Some(editor);
    let rows = short_screen(&mut app, 12);
    assert!(
        rows[1].contains("Rename 2 items: one name per line, Ctrl+S then Esc"),
        "{rows:#?}"
    );
    assert!(!rows[1].contains("a.txt"), "{rows:#?}");
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 12)).unwrap();
    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    let top = text.lines().nth(1).unwrap();
    assert!(top.contains("Rename 2 it"), "{text}");
    assert!(top.contains('\u{2026}'), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_branch_stands_out_in_the_git_status_row() {
    let yellow = Style::default().fg(Color::Yellow);
    let line = branch_status_line("git: main \u{2191}2 \u{b7} 1 modified".to_string(), yellow);
    let spans: Vec<(&str, Style)> = line
        .spans
        .iter()
        .map(|span| (span.content.as_ref(), span.style))
        .collect();
    assert_eq!(
        spans,
        [
            ("git: ", Style::default()),
            ("main \u{2191}2", yellow),
            (" \u{b7} 1 modified", Style::default()),
        ]
    );
    // Without the label, or the counters, the branch is still the one lit.
    let line = branch_status_line("ma\u{2026}".to_string(), yellow);
    assert_eq!(line.spans[1].content, "ma\u{2026}");
    assert_eq!(line.spans[1].style, yellow);
}
