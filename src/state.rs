use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::pane::{PaneView, SortKey};

#[derive(Debug, Clone)]
pub struct LastDirs {
    pub left: PathBuf,
    pub right: PathBuf,
}

fn config_dir() -> Option<PathBuf> {
    #[cfg(test)]
    return test_dir::get();
    #[cfg(not(test))]
    Some(dirs::config_dir()?.join("peter-commander"))
}

/// Under test, no settings or last directories at all — never the user's
/// own — unless a test hands its thread a directory of its own for them.
#[cfg(test)]
pub mod test_dir {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub fn set(dir: Option<PathBuf>) {
        DIR.with(|cell| *cell.borrow_mut() = dir);
    }

    pub(super) fn get() -> Option<PathBuf> {
        DIR.with(|cell| cell.borrow().clone())
    }
}

fn state_file() -> Option<PathBuf> {
    Some(config_dir()?.join("last_dirs"))
}

fn sort_file() -> Option<PathBuf> {
    Some(config_dir()?.join("sort"))
}

/// Each pane's sort, as `(key, reversed)`.
pub type PaneSort = (SortKey, bool);

/// The left and right panes' sorts from last session, one `key reversed`
/// line each (e.g. `size false`). `None` if missing or unreadable.
pub fn load_sorts() -> Option<(PaneSort, PaneSort)> {
    parse_sorts(&fs::read_to_string(sort_file()?).ok()?)
}

fn parse_sorts(contents: &str) -> Option<(PaneSort, PaneSort)> {
    let parse = |line: &str| {
        let (key, reversed) = line.split_once(' ')?;
        Some((
            SortKey::from_key(key.trim())?,
            reversed.trim().parse().ok()?,
        ))
    };
    let mut lines = contents.lines();
    Some((parse(lines.next()?)?, parse(lines.next()?)?))
}

pub fn save_sorts(left: PaneSort, right: PaneSort) {
    let Some(path) = sort_file() else { return };
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let _ = fs::write(path, format_sorts(left, right));
}

fn format_sorts(left: PaneSort, right: PaneSort) -> String {
    format!(
        "{} {}\n{} {}\n",
        left.0.key(),
        left.1,
        right.0.key(),
        right.1
    )
}

fn views_file() -> Option<PathBuf> {
    Some(config_dir()?.join("views"))
}

/// The left and right panes' views (Left/Right menus) from last session,
/// one `mode size date time [tree [columns]]` line each (e.g. `full true
/// true false tree one`), in a file of its own: `settings` holds only
/// on/off switches. In Brief the flags are the columns Full brings back;
/// `columns` is Two Columns, `one` or `two`. A line without the last words
/// (from before the tree, or before Two Columns) is a flat listing in one
/// column; an older pc reading the new file just ignores the last word.
/// `None` if missing or unreadable.
pub fn load_views() -> Option<(PaneView, PaneView)> {
    parse_views(&fs::read_to_string(views_file()?).ok()?)
}

fn parse_views(contents: &str) -> Option<(PaneView, PaneView)> {
    let parse = |line: &str| {
        let mut words = line.split_whitespace();
        let brief = match words.next()? {
            "full" => false,
            "brief" => true,
            _ => return None,
        };
        let mut flag = || words.next()?.parse().ok();
        let (size, date, time) = (flag()?, flag()?, flag()?);
        let tree = match words.next() {
            None | Some("flat") => false,
            Some("tree") => true,
            Some(_) => return None,
        };
        let two_columns = match words.next() {
            None | Some("one") => false,
            Some("two") => true,
            Some(_) => return None,
        };
        Some(
            PaneView {
                brief,
                size,
                date,
                time,
                tree,
                two_columns,
            }
            .normalized(),
        )
    };
    let mut lines = contents.lines();
    Some((parse(lines.next()?)?, parse(lines.next()?)?))
}

pub fn save_views(left: PaneView, right: PaneView) {
    let Some(path) = views_file() else { return };
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let _ = fs::write(path, format_views(left, right));
}

fn format_views(left: PaneView, right: PaneView) -> String {
    let line = |view: PaneView| {
        format!(
            "{} {} {} {} {} {}\n",
            if view.brief { "brief" } else { "full" },
            view.size,
            view.date,
            view.time,
            if view.tree { "tree" } else { "flat" },
            if view.two_columns { "two" } else { "one" }
        )
    };
    format!("{}{}", line(left), line(right))
}

fn pack_format_file() -> Option<PathBuf> {
    Some(config_dir()?.join("pack_format"))
}

/// The format Pack used last (`zip` or `tar.gz`), in a file of its
/// own: `settings` holds only on/off switches.
pub fn load_pack_format() -> Option<String> {
    let contents = fs::read_to_string(pack_format_file()?).ok()?;
    Some(contents.trim().to_string())
}

pub fn save_pack_format(label: &str) {
    let Some(path) = pack_format_file() else {
        return;
    };
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let _ = fs::write(path, format!("{label}\n"));
}

fn split_file() -> Option<PathBuf> {
    Some(config_dir()?.join("split"))
}

/// The left side's share of the panes' width, in per-mille, as the divider
/// was last dragged to — in a file of its own, like the Pack format:
/// `settings` holds only on/off switches. `None` if missing, unreadable or
/// out of range.
pub fn load_split() -> Option<u16> {
    parse_split(&fs::read_to_string(split_file()?).ok()?)
}

fn parse_split(contents: &str) -> Option<u16> {
    contents
        .trim()
        .parse()
        .ok()
        .filter(|permille| (1..1000).contains(permille))
}

pub fn save_split(permille: u16) {
    let Some(path) = split_file() else { return };
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let _ = fs::write(path, format!("{permille}\n"));
}

fn settings_file() -> Option<PathBuf> {
    Some(config_dir()?.join("settings"))
}

pub fn load() -> Option<LastDirs> {
    let path = state_file()?;
    let contents = fs::read_to_string(path).ok()?;
    let mut lines = contents.lines();
    // Older versions of this file may carry a `\\?\`-prefixed verbatim path
    // (from `fs::canonicalize` on Windows, before that got cleaned up) —
    // strip it here too so a stale saved path doesn't outlive the fix.
    let left = crate::pane::strip_verbatim_prefix(PathBuf::from(lines.next()?));
    let right = crate::pane::strip_verbatim_prefix(PathBuf::from(lines.next()?));

    if left.is_dir() && right.is_dir() {
        Some(LastDirs { left, right })
    } else {
        None
    }
}

pub fn save(left: &Path, right: &Path) {
    let Some(path) = state_file() else { return };
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let contents = format!("{}\n{}\n", left.display(), right.display());
    let _ = fs::write(path, contents);
}

/// Settings are stored as simple `key=true`/`key=false` lines, keyed by a
/// stable string (independent of the setting's display label) so future
/// settings can be added without touching this format.
pub fn load_settings() -> HashMap<String, bool> {
    match settings_file() {
        Some(path) => load_settings_from(&path),
        None => HashMap::new(),
    }
}

fn load_settings_from(path: &Path) -> HashMap<String, bool> {
    let mut map = HashMap::new();
    let Ok(contents) = fs::read_to_string(path) else {
        return map;
    };
    for line in contents.lines() {
        if let Some((key, value)) = line.split_once('=')
            && let Ok(parsed) = value.trim().parse::<bool>()
        {
            map.insert(key.trim().to_string(), parsed);
        }
    }
    map
}

pub fn save_settings(pairs: &[(&str, bool)]) {
    if let Some(path) = settings_file() {
        save_settings_to(&path, pairs);
    }
}

fn save_settings_to(path: &Path, pairs: &[(&str, bool)]) {
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let mut contents = String::new();
    for (key, value) in pairs {
        contents.push_str(&format!("{key}={value}\n"));
    }
    let _ = fs::write(path, contents);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_sorts_and_rejects_garbage() {
        let text = format_sorts((SortKey::Size, false), (SortKey::Name, true));
        assert_eq!(
            parse_sorts(&text),
            Some(((SortKey::Size, false), (SortKey::Name, true)))
        );
        assert_eq!(parse_sorts("size false\n"), None);
        assert_eq!(parse_sorts("bogus false\nname true\n"), None);
    }

    #[test]
    fn round_trips_views_and_rejects_garbage() {
        let left = PaneView {
            brief: true,
            two_columns: true,
            ..PaneView::default()
        };
        let right = PaneView {
            date: false,
            tree: true,
            ..PaneView::default()
        };
        let text = format_views(left, right);
        assert_eq!(
            text,
            "brief true true true flat two\nfull true false true tree one\n"
        );
        assert_eq!(parse_views(&text), Some((left, right)));
        assert_eq!(
            parse_views("full true true true tre\nfull true true true\n"),
            None
        );
        assert_eq!(parse_views("full true true true\n"), None);
        assert_eq!(
            parse_views("wide true true true\nfull true true true\n"),
            None
        );
        assert_eq!(parse_views("full true true\nfull true true true\n"), None);
        assert_eq!(
            parse_views("brief true true true flat three\nfull true true true\n"),
            None
        );
    }

    /// A file from before Two Columns (five words a line) is one column.
    #[test]
    fn loads_views_saved_before_two_columns_as_one_column() {
        let (left, right) =
            parse_views("brief true true true flat\nfull true true true tree\n").unwrap();
        assert!(left.brief && !left.two_columns);
        assert!(right.tree && !right.two_columns);
    }

    #[test]
    fn loads_views_saved_before_the_tree_and_full_with_no_columns_as_brief() {
        let (left, right) = parse_views("brief true false true\nfull false false false\n").unwrap();
        assert_eq!(
            left,
            PaneView {
                brief: true,
                date: false,
                ..PaneView::default()
            }
        );
        assert!(!left.tree);
        assert!(right.brief);
    }

    #[test]
    fn parses_the_split_and_rejects_garbage() {
        assert_eq!(parse_split("620\n"), Some(620));
        assert_eq!(parse_split("0"), None);
        assert_eq!(parse_split("1000"), None);
        assert_eq!(parse_split("wide"), None);
    }

    #[test]
    fn round_trips_last_dirs() {
        let tmp = std::env::temp_dir().join("pc_state_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("left")).unwrap();
        fs::create_dir_all(tmp.join("right")).unwrap();

        let path = tmp.join("last_dirs");
        let contents = format!(
            "{}\n{}\n",
            tmp.join("left").display(),
            tmp.join("right").display()
        );
        fs::write(&path, contents).unwrap();

        let loaded = fs::read_to_string(&path).unwrap();
        let mut lines = loaded.lines();
        let left = PathBuf::from(lines.next().unwrap());
        let right = PathBuf::from(lines.next().unwrap());
        assert!(left.is_dir());
        assert!(right.is_dir());

        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn round_trips_settings() {
        let path = std::env::temp_dir().join("pc_state_test_settings");
        let _ = fs::remove_file(&path);

        save_settings_to(
            &path,
            &[("wait_after_shell_command", false), ("other", true)],
        );
        let loaded = load_settings_from(&path);

        assert_eq!(loaded.get("wait_after_shell_command"), Some(&false));
        assert_eq!(loaded.get("other"), Some(&true));

        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn missing_settings_file_loads_empty() {
        let path = std::env::temp_dir().join("pc_state_test_settings_missing");
        let _ = fs::remove_file(&path);

        let loaded = load_settings_from(&path);

        assert!(loaded.is_empty());
    }
}
