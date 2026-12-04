use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::Result;

use crate::archive::{self, Archive};
use crate::git::{Commit, HISTORY_PAGE, HistoryCommit, RepoStatus};
use crate::git_diff::{self, ChangeRow, CommitFile, Group};

/// Whether `path` counts as "executable" — the same thing Enter checks to
/// decide whether to run it. On Unix this is the permission bit; Windows
/// has no such bit, so it goes by extension instead (the same signal the
/// shell itself uses, via `PATHEXT`).
#[cfg(unix)]
fn is_executable_file(_path: &Path, metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(windows)]
fn is_executable_file(path: &Path, _metadata: &fs::Metadata) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_lowercase().as_str(), "exe" | "bat" | "cmd" | "com"))
}

/// Whether "hide hidden files" should skip this entry. Unix hides by
/// dotfile-naming convention only. Windows keeps that (dotfiles like
/// `.gitignore` are common even there) but additionally hides via the
/// Hidden file attribute — this is also how Windows marks the legacy
/// localized-name compatibility junctions in the user profile (e.g. "Moje
/// Dokumenty" alongside the real "Documents"), which additionally deny
/// direct access (`ERROR_ACCESS_DENIED`) if entered, so hiding them by
/// convention avoids a dead end in the listing rather than just a cosmetic
/// duplicate.
#[cfg(windows)]
fn is_hidden_entry(name: &str, metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    name.starts_with('.') || metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(unix)]
fn is_hidden_entry(name: &str, _metadata: &fs::Metadata) -> bool {
    name.starts_with('.')
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// The entry's name — and in the tree (`PaneView::tree`), for a row
    /// below the top level, its path from the pane's directory,
    /// `/`-separated (`src/ui/tests.rs`): what tells one row from another,
    /// for marks and the cursor. `leaf` is the name alone; `Pane::entry_path`
    /// where it is on disk.
    pub name: String,
    /// How deep in the tree the row is: 0 for the pane's own directory's.
    pub depth: usize,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Whether this is a file with an executable permission bit set — the
    /// same thing Enter checks to decide whether to run it.
    pub is_executable: bool,
}

impl Entry {
    /// The ".." pseudo-entry at the top of a listing.
    fn parent() -> Entry {
        Entry {
            name: "..".to_string(),
            depth: 0,
            is_dir: true,
            size: 0,
            modified: None,
            is_executable: false,
        }
    }

    /// The entry's own name, without the directories above it in the tree.
    pub fn leaf(&self) -> &str {
        self.name
            .rsplit_once('/')
            .map_or(&self.name, |(_, leaf)| leaf)
    }

    /// The tree row's directory, from the pane's (`""` at the top level).
    pub fn parent_rel(&self) -> &str {
        self.name.rsplit_once('/').map_or("", |(parent, _)| parent)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Extension,
    Size,
    Modified,
}

impl SortKey {
    /// Size and date read most usefully biggest/newest first (as in Norton
    /// and Total Commander); name and extension A→Z.
    fn descending_by_default(self) -> bool {
        matches!(self, SortKey::Size | SortKey::Modified)
    }

    pub const ALL: [SortKey; 4] = [
        SortKey::Name,
        SortKey::Extension,
        SortKey::Size,
        SortKey::Modified,
    ];

    /// Stable identifier for the saved state file, independent of `label`.
    pub fn key(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Extension => "extension",
            SortKey::Size => "size",
            SortKey::Modified => "modified",
        }
    }

    pub fn from_key(key: &str) -> Option<SortKey> {
        SortKey::ALL.into_iter().find(|sort| sort.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "Name",
            SortKey::Extension => "Type",
            SortKey::Size => "Size",
            SortKey::Modified => "Date",
        }
    }
}

/// How a pane lists its entries, set from its Left/Right menu and kept
/// for the next start (see `state::save_views`): Brief is the names
/// alone, in one column; Full adds the Size, Date and Time columns that
/// are switched on (a pane too narrow for them still drops some). Brief
/// is no more than Full with no column: `size`, `date` and `time` are
/// then the columns Full brings back (none: all three). Tree lists the
/// directories' contents below them, either way. Two Columns lays Brief's
/// names out in two columns, as Norton Commander's Brief did: kept in Full
/// and in the tree, which ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneView {
    pub brief: bool,
    pub size: bool,
    pub date: bool,
    pub time: bool,
    pub tree: bool,
    pub two_columns: bool,
}

impl Default for PaneView {
    fn default() -> Self {
        PaneView {
            brief: false,
            size: true,
            date: true,
            time: true,
            tree: false,
            two_columns: false,
        }
    }
}

impl PaneView {
    /// Full with no column is Brief (an old `views` file can say so).
    pub fn normalized(mut self) -> Self {
        if !self.brief && !self.size && !self.date && !self.time {
            self.brief = true;
        }
        self
    }

    /// Whether the column is shown: on, and not in Brief.
    pub fn shows(&self, column: Column) -> bool {
        !self.brief
            && match column {
                Column::Size => self.size,
                Column::Date => self.date,
                Column::Time => self.time,
            }
    }

    /// Full: the columns it had before Brief, or all three.
    pub fn set_full(&mut self) {
        if !self.size && !self.date && !self.time {
            (self.size, self.date, self.time) = (true, true, true);
        }
        self.brief = false;
    }

    /// Brief: no columns, the ones there were kept for Full.
    pub fn set_brief(&mut self) {
        self.brief = true;
    }

    /// A column's tick: in Brief it's Full with just that column; unticking
    /// the last one is Brief.
    pub fn toggle(&mut self, column: Column) {
        if self.brief {
            self.brief = false;
            (self.size, self.date, self.time) = (false, false, false);
        }
        let flag = match column {
            Column::Size => &mut self.size,
            Column::Date => &mut self.date,
            Column::Time => &mut self.time,
        };
        *flag = !*flag;
        if !self.size && !self.date && !self.time {
            self.brief = true;
        }
    }
}

/// Full's columns, each on or off in the Left/Right menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Size,
    Date,
    Time,
}

/// Shell-style wildcard match: `*` is any run of characters (including
/// none), `?` exactly one.
fn wildcard_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    // Where the last `*` was, and how much of the name it has swallowed.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if let Some((star_p, star_n)) = star {
            p = star_p + 1;
            n = star_n + 1;
            star = Some((star_p, star_n + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

fn extension_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Only the sort key itself is flipped by `descending`; ties always fall
/// back to A→Z by name, so e.g. directories (all "equal" under a size sort)
/// stay alphabetical whichever way sizes run.
fn compare_entries(a: &Entry, b: &Entry, key: SortKey, descending: bool) -> std::cmp::Ordering {
    let by_name = || a.name.to_lowercase().cmp(&b.name.to_lowercase());
    let primary = match key {
        SortKey::Name => by_name(),
        SortKey::Extension => extension_of(&a.name).cmp(&extension_of(&b.name)),
        // A directory's own metadata length isn't its content size, so
        // directories stay alphabetical under a size sort.
        SortKey::Size if a.is_dir && b.is_dir => std::cmp::Ordering::Equal,
        SortKey::Size => a.size.cmp(&b.size),
        SortKey::Modified => a.modified.cmp(&b.modified),
    };
    let primary = if descending {
        primary.reverse()
    } else {
        primary
    };
    primary.then_with(by_name)
}

/// Where a pane is: a directory on disk, or a directory inside an archive,
/// which the pane shows like any other but read-only.
#[derive(Debug, Clone)]
pub enum Location {
    Dir(PathBuf),
    Archive {
        archive: Arc<Archive>,
        /// The directory inside it, `/`-separated; `""` for its top.
        inner: String,
    },
}

impl Location {
    /// The directory on disk the pane is in: the one it shows, or the one
    /// holding the archive. Where commands run, and what the next start
    /// comes back to.
    pub fn real_dir(&self) -> &Path {
        match self {
            Location::Dir(path) => path,
            Location::Archive { archive, .. } => archive.path.parent().unwrap_or(&archive.path),
        }
    }

    /// The path the pane shows: inside an archive, the archive's own path
    /// with the directory in it after (`/home/x/foo.zip/sub`). Never a real
    /// path there, since the archive is a file.
    pub fn shown(&self) -> PathBuf {
        match self {
            Location::Dir(path) => path.clone(),
            Location::Archive { archive, inner } => archive::join_path(&archive.path, inner),
        }
    }

    /// What tells a change: the directory itself, or the archive file.
    fn stamp_path(&self) -> &Path {
        match self {
            Location::Dir(path) => path,
            Location::Archive { archive, .. } => &archive.path,
        }
    }
}

/// Ctrl+G: the repo's changes listed in the pane instead of its directory,
/// as VS Code's Source Control lists them (see `git_diff::change_rows`),
/// then the branch's commits not pushed yet, then the rest of its history
/// (read a page at a time, see `History`). A commit is entered like a
/// directory (`CommitView`). The directory listing stays as it was behind
/// it, cursor and all, for Esc to go back to.
#[derive(Debug, Default)]
pub struct ChangesView {
    pub rows: Vec<ChangeRow>,
    /// The unpushed commits, newest first, listed after `rows`.
    pub commits: Vec<Commit>,
    /// HEAD's other commits, listed after `commits`.
    pub history: History,
    /// Into `rows`, then on into `commits` and `history`; the group
    /// headers between them aren't rows.
    pub selected: usize,
    /// The status the rows are from: a new one rebuilds them.
    built_from: Option<Arc<RepoStatus>>,
    /// The first row shown, kept from one frame to the next so the list
    /// scrolls only as the cursor needs (see `ui::draw_changes_pane`).
    pub offset: std::cell::Cell<usize>,
    /// Where the cursor goes once a status asked after F2 comes: the next
    /// file in the group it was in, or else the file it staged or
    /// unstaged, in the group it went to.
    pub follow: Option<Follow>,
    /// The commit entered, listed in place of all the above.
    pub commit: Option<CommitView>,
    /// How many rows the list showed last time it was drawn: the next
    /// page of History is asked for once the cursor is that near its end.
    pub shown_height: std::cell::Cell<usize>,
}

/// The Changes view's History: HEAD's commits but for the unpushed ones
/// listed above it, newest first, read with `git log` on a thread of its
/// own `HISTORY_PAGE` at a time — the first page as soon as there's a
/// status, each next one once the cursor gets near the end.
#[derive(Debug, Default)]
pub struct History {
    pub commits: Vec<HistoryCommit>,
    /// What the commits are read for; a status with another HEAD or other
    /// unpushed commits reads them again from the top.
    key: Option<HistoryKey>,
    /// How many commits git has given so far, the unpushed ones it gave
    /// too: where the next page starts.
    seen: usize,
    /// Git gave fewer than asked (or failed): there's no next page.
    pub done: bool,
    /// Git's message if a page failed.
    pub error: Option<String>,
    reading: Option<HistoryRead>,
}

/// What a `History` is read for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HistoryKey {
    root: PathBuf,
    /// HEAD's full hash.
    head: String,
    /// The unpushed commits' hashes, left out of History.
    unpushed: Vec<String>,
}

#[derive(Debug)]
struct HistoryRead {
    key: HistoryKey,
    skip: usize,
    handle: std::thread::JoinHandle<Result<Vec<HistoryCommit>, String>>,
}

impl History {
    /// Whether a page is being read.
    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// Whether there's a History to show: not before the first commit,
    /// nor before git has given any of it.
    pub fn is_shown(&self) -> bool {
        self.key.is_some() && (!self.commits.is_empty() || self.error.is_some())
    }

    /// Read for `status` from now on: from the top again if HEAD or the
    /// unpushed commits changed. The commits listed stay till the first
    /// page comes, so the list doesn't blink.
    fn follow(&mut self, status: &RepoStatus) {
        let key = status.head_oid.as_ref().map(|head| HistoryKey {
            root: status.root.clone(),
            head: head.clone(),
            unpushed: status.unpushed.iter().map(|c| c.hash.clone()).collect(),
        });
        if key == self.key {
            return;
        }
        self.key = key;
        self.reading = None;
        self.error = None;
        match &self.key {
            Some(_) => {
                self.done = false;
                self.read(0);
            }
            None => {
                self.commits.clear();
                self.seen = 0;
                self.done = true;
            }
        }
    }

    /// Asks git for the page from `skip` on.
    fn read(&mut self, skip: usize) {
        let Some(key) = self.key.clone() else {
            return;
        };
        let (root, head) = (key.root.clone(), key.head.clone());
        let handle =
            std::thread::spawn(move || crate::git::history(&root, &head, skip, HISTORY_PAGE));
        self.reading = Some(HistoryRead { key, skip, handle });
    }

    /// Takes in a page git has given: the first one in place of the list,
    /// each next one after it.
    fn take_page(&mut self, page: Result<Vec<HistoryCommit>, String>, skip: usize) {
        match page {
            Ok(page) => {
                if skip == 0 {
                    self.commits.clear();
                }
                self.seen = skip + page.len();
                self.done = page.len() < HISTORY_PAGE;
                let unpushed = self.key.as_ref().map(|key| &key.unpushed);
                self.commits.extend(
                    page.into_iter()
                        .filter(|c| unpushed.is_none_or(|u| !u.contains(&c.commit.hash))),
                );
            }
            Err(err) => {
                if skip == 0 {
                    self.commits.clear();
                }
                self.error = Some(err);
                self.done = true;
            }
        }
    }

    /// The page being read, once git is done, if it's still for what's
    /// listed now: where it started, when one was taken in.
    fn poll(&mut self) -> Option<usize> {
        let read = self.reading.take_if(|read| read.handle.is_finished())?;
        let page = read
            .handle
            .join()
            .unwrap_or_else(|_| Err("git log failed".to_string()));
        if self.key.as_ref() != Some(&read.key) {
            return None;
        }
        self.take_page(page, read.skip);
        Some(read.skip)
    }

    /// The next page asked for, if there's one and none is being read.
    fn read_more(&mut self) {
        if !self.done && self.reading.is_none() && self.error.is_none() {
            self.read(self.seen);
        }
    }
}

/// Whether the next page of History is wanted: the cursor (`cursor`, as
/// `selected` counts) or the first line shown (`top`) within a screenful
/// (`screen` rows) of the end of the `total` rows listed.
pub fn wants_more(cursor: usize, top: usize, total: usize, screen: usize) -> bool {
    let screen = screen.max(1);
    cursor + screen >= total || top + 2 * screen >= total
}

/// A path for the Changes view's cursor to follow to its new row — or,
/// with `stay`, the row to keep it on in the group it was in.
#[derive(Debug, Clone)]
pub struct Follow {
    pub path: String,
    /// The group it's looked for in first; any row of it else.
    pub group: Option<Group>,
    /// F2: the group the file was in and its other files there, nearest
    /// first (those after it, then those before) — the cursor goes onto the
    /// first of them still in it, and follows `path` only once none is.
    pub stay: Option<(Group, Vec<String>)>,
    /// Statuses asked before this are from before the change.
    pub since: std::time::Instant,
}

/// An unpushed commit entered from the Changes view: `..` and then the
/// files it changed, which git is asked for on a thread of its own. A
/// commit never changes, so they're asked once.
#[derive(Debug)]
pub struct CommitView {
    pub commit: Commit,
    /// `None` while git is reading them; git's message if it failed.
    pub files: Option<Result<Vec<CommitFile>, String>>,
    reading: Option<std::thread::JoinHandle<Result<Vec<CommitFile>, String>>>,
    /// 0 is `..`, then into `files`.
    pub selected: usize,
    /// As `ChangesView::offset`.
    pub offset: std::cell::Cell<usize>,
    /// Entered from History rather than from the unpushed commits: never
    /// left for not being listed (see `ChangesView::update`).
    pub from_history: bool,
}

impl CommitView {
    fn new(commit: Commit, root: PathBuf) -> Self {
        let asked = commit.clone();
        let reading = std::thread::spawn(move || git_diff::commit_files(&root, &asked));
        CommitView {
            commit,
            files: None,
            reading: Some(reading),
            selected: 0,
            offset: Default::default(),
            from_history: false,
        }
    }

    /// For tests: a commit entered whose files git has given already.
    #[cfg(test)]
    pub fn with_files(commit: Commit, files: Vec<CommitFile>) -> Self {
        CommitView {
            commit,
            files: Some(Ok(files)),
            reading: None,
            selected: 0,
            offset: Default::default(),
            from_history: false,
        }
    }

    /// The files, once git has said (none if it failed).
    pub fn file_list(&self) -> &[CommitFile] {
        match &self.files {
            Some(Ok(files)) => files,
            _ => &[],
        }
    }

    /// The file under the cursor; `None` on `..`.
    pub fn selected_file(&self) -> Option<&CommitFile> {
        self.file_list().get(self.selected.checked_sub(1)?)
    }

    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// For tests: waits for git to give the files.
    #[cfg(test)]
    pub fn wait(&mut self) {
        if let Some(reading) = self.reading.take() {
            self.files = Some(reading.join().unwrap_or_else(|_| Err(String::new())));
        }
    }

    /// Takes in the files once git is done.
    fn poll(&mut self) {
        if let Some(reading) = self.reading.take_if(|reading| reading.is_finished()) {
            self.files = Some(
                reading
                    .join()
                    .unwrap_or_else(|_| Err("git diff-tree failed".to_string())),
            );
        }
    }
}

impl ChangesView {
    /// Whether git has answered yet.
    pub fn is_waiting(&self) -> bool {
        self.built_from.is_none()
    }

    /// The top of the repo the rows are from, once git has answered.
    fn root(&self) -> Option<&Path> {
        self.built_from.as_ref().map(|status| status.root.as_path())
    }

    /// The working-tree change under the cursor — none on a commit, or in
    /// one: F2 and F8 never touch what a commit has.
    pub fn selected_row(&self) -> Option<&ChangeRow> {
        if self.commit.is_some() {
            return None;
        }
        self.rows.get(self.selected)
    }

    /// The unpushed commit under the cursor, in the list.
    pub fn selected_commit(&self) -> Option<&Commit> {
        if self.commit.is_some() {
            return None;
        }
        let idx = self.selected.checked_sub(self.rows.len())?;
        match idx.checked_sub(self.commits.len()) {
            None => self.commits.get(idx),
            Some(idx) => self.history.commits.get(idx).map(|h| &h.commit),
        }
    }

    /// The History commit under the cursor, in the list.
    fn selected_history_commit(&self) -> Option<&Commit> {
        if self.commit.is_some() {
            return None;
        }
        let idx = self
            .selected
            .checked_sub(self.rows.len() + self.commits.len())?;
        self.history.commits.get(idx).map(|h| &h.commit)
    }

    /// The file under the cursor in the commit entered, and the commit.
    pub fn selected_commit_file(&self) -> Option<(&Commit, &CommitFile)> {
        let view = self.commit.as_ref()?;
        Some((&view.commit, view.selected_file()?))
    }

    /// The rows the cursor goes through: the changes and the commits.
    fn len(&self) -> usize {
        self.rows.len() + self.commits.len() + self.history.commits.len()
    }

    /// The rows from `status`, unless they're from it already — the
    /// cursor on the same path in the same group (or the same commit) if
    /// it's still there, else where it was. A commit entered that's no
    /// longer unpushed (pushed, amended) is left, back to the list.
    fn update(&mut self, status: &Arc<RepoStatus>) {
        if self
            .built_from
            .as_ref()
            .is_some_and(|built| Arc::ptr_eq(built, status))
        {
            return;
        }
        let was_row = self.selected_row().map(|row| (row.group, row.path.clone()));
        let was_commit = self.selected_commit().map(|commit| commit.hash.clone());
        self.rows = git_diff::change_rows(status);
        self.commits = status.unpushed.clone();
        self.history.follow(status);
        self.built_from = Some(Arc::clone(status));
        if let Some((group, path)) = was_row
            && let Some(idx) = self
                .rows
                .iter()
                .position(|row| row.group == group && row.path == path)
        {
            self.selected = idx;
        }
        if let Some(hash) = was_commit {
            self.select_commit(&hash);
        }
        // One entered from History stays: a commit never changes, and it
        // may be on a page not read again yet.
        let gone = self.commit.as_ref().is_some_and(|view| {
            !view.from_history && !self.commits.iter().any(|c| c.hash == view.commit.hash)
        });
        if gone {
            self.commit = None;
            self.selected = self.rows.len();
        }
        self.selected = self.selected.min(self.len().saturating_sub(1));
    }

    /// The cursor on the commit `hash`, if it's listed.
    fn select_commit(&mut self, hash: &str) {
        let listed = self
            .commits
            .iter()
            .chain(self.history.commits.iter().map(|h| &h.commit))
            .position(|c| c.hash == hash);
        if let Some(idx) = listed {
            self.selected = self.rows.len() + idx;
        }
    }

    /// History brought up to date: a page git has given taken in (the
    /// cursor kept on its commit when the list was read again from the
    /// top), and the next one asked for once the cursor, or the list
    /// scrolled by the wheel (`wheel_top`), is near the end.
    fn poll_history(&mut self, wheel_top: Option<usize>) {
        let was = self.selected_history_commit().map(|c| c.hash.clone());
        if let Some(skip) = self.history.poll() {
            if skip == 0
                && let Some(hash) = was
            {
                self.select_commit(&hash);
            }
            if self.commit.is_none() {
                self.selected = self.selected.min(self.len().saturating_sub(1));
            }
        }
        if self.commit.is_some() || self.history.key.is_none() {
            return;
        }
        let top = wheel_top.unwrap_or(self.offset.get());
        if wants_more(self.selected, top, self.len(), self.shown_height.get()) {
            self.history.read_more();
        }
    }

    /// For tests: History as if git had given `commits` for `status`
    /// (`done`: all of them).
    #[cfg(test)]
    pub fn set_history(&mut self, status: &RepoStatus, commits: Vec<HistoryCommit>, done: bool) {
        self.history.key = status.head_oid.as_ref().map(|head| HistoryKey {
            root: status.root.clone(),
            head: head.clone(),
            unpushed: status.unpushed.iter().map(|c| c.hash.clone()).collect(),
        });
        self.history.reading = None;
        self.history.seen = commits.len();
        self.history.commits = commits;
        self.history.done = done;
    }

    /// For tests: the next page of History wanted, as `poll_history` asks.
    #[cfg(test)]
    pub fn poll_history_for_test(&mut self) {
        self.poll_history(None);
    }

    /// The cursor on `path`'s row in `group` (or its first row, or where it
    /// was if it has none).
    fn select_path(&mut self, path: &str, group: Option<Group>) {
        let in_group = self
            .rows
            .iter()
            .position(|row| row.path == path && Some(row.group) == group);
        if let Some(idx) = in_group.or_else(|| self.rows.iter().position(|row| row.path == path)) {
            self.selected = idx;
        }
    }

    /// The cursor where `follow` says, now that the rows are from after
    /// the change.
    fn resolve_follow(&mut self, follow: &Follow) {
        if let Some((group, others)) = &follow.stay {
            let kept = others.iter().find_map(|path| {
                self.rows
                    .iter()
                    .position(|row| row.group == *group && row.path == *path)
            });
            if let Some(idx) = kept {
                self.selected = idx;
                return;
            }
        }
        self.select_path(&follow.path, follow.group);
    }

    /// The other files in `row`'s group, nearest first — those after it,
    /// then those before — for F2 to keep the cursor there (`Follow`).
    pub fn neighbours_in_group(&self, row: &ChangeRow) -> Vec<String> {
        let in_group: Vec<&ChangeRow> = self.rows.iter().filter(|r| r.group == row.group).collect();
        let Some(at) = in_group.iter().position(|r| r.path == row.path) else {
            return Vec::new();
        };
        in_group[at + 1..]
            .iter()
            .chain(in_group[..at].iter().rev())
            .map(|r| r.path.clone())
            .collect()
    }

    /// The cursor on `path`'s row in `group`, if it's listed; whether it is.
    pub fn select_in_group(&mut self, path: &str, group: Group) -> bool {
        match self
            .rows
            .iter()
            .position(|row| row.group == group && row.path == path)
        {
            Some(idx) if self.commit.is_none() => {
                self.selected = idx;
                true
            }
            _ => false,
        }
    }

    /// Moves the cursor by `step` rows, held to the list (or to the
    /// commit's `..` and files).
    fn step(&mut self, step: isize) {
        if let Some(view) = &mut self.commit {
            let last = view.file_list().len();
            view.selected = view.selected.saturating_add_signed(step).min(last);
            return;
        }
        let last = self.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(step).min(last);
    }

    /// The cursor on row `idx`, counted as `selected` counts.
    fn select(&mut self, idx: usize) {
        match &mut self.commit {
            Some(view) => view.selected = idx.min(view.file_list().len()),
            None => self.selected = idx.min(self.len().saturating_sub(1)),
        }
    }

    /// The cursor on the first row.
    fn cursor_to_top(&mut self) {
        match &mut self.commit {
            Some(view) => view.selected = 0,
            None => self.selected = 0,
        }
    }

    /// Enter on a commit: its files listed (`root` is the repo's top, for
    /// git). `false` if the cursor isn't on one.
    pub fn enter_commit(&mut self, root: &Path) -> bool {
        let Some(commit) = self.selected_commit().cloned() else {
            return false;
        };
        let from_history = self.selected_history_commit().is_some();
        let mut view = CommitView::new(commit, root.to_path_buf());
        view.from_history = from_history;
        self.commit = Some(view);
        true
    }

    /// `..` in a commit: back to the list, on that commit.
    pub fn leave_commit(&mut self) {
        if let Some(view) = self.commit.take() {
            self.select_commit(&view.commit.hash);
        }
    }

    /// Whether a commit's files are still being read.
    pub fn is_reading_commit(&self) -> bool {
        self.commit.as_ref().is_some_and(CommitView::is_reading)
    }
}

/// How often the Changes view asks git again while it's open: a file saved
/// in another directory changes nothing the pane would notice.
const CHANGES_REFRESH: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug)]
pub struct Pane {
    pub location: Location,
    pub entries: Vec<Entry>,
    pub selected: usize,
    /// Whether dotfiles (names starting with `.`) are filtered out of the
    /// listing. The ".." pseudo-entry is always shown regardless.
    pub hide_hidden: bool,
    /// Names tagged with Insert, independent of the cursor position — F5/
    /// F6/F8 act on this whole set when it's non-empty, instead of just the
    /// entry under the cursor. Never contains "..".
    pub marked: HashSet<String>,
    pub sort_key: SortKey,
    /// Flips `sort_key`'s natural direction (see
    /// `SortKey::descending_by_default`).
    pub sort_reversed: bool,
    /// Full or Brief, and Full's columns (the Left/Right menu).
    pub view: PaneView,
    /// The tree's directories shown open, by their full path: kept across
    /// Enter and `..` (a directory left upwards shows open in its parent),
    /// and dropped once one under the pane's directory is closed or gone.
    expanded: HashSet<PathBuf>,
    /// How each open directory of the tree looked when it was listed, as
    /// `listed_as` for the pane's own.
    nested_listed_as: Vec<(PathBuf, Option<DirStamp>)>,
    /// How the directory looked when it was last listed, to tell when it
    /// has changed since (see `changed_on_disk`).
    listed_as: Option<DirStamp>,
    /// See `Pane::unlisted`.
    unlisted: bool,
    /// What git says about this directory, if it's in a work tree; looked
    /// at again after each reload (see `App::poll_git`). Never asked
    /// inside an archive.
    pub git: crate::git::GitState,
    /// The archive the pane is in changed on disk and isn't in the cache
    /// as it is now: it's listed from the old index until the app has a
    /// new one made in the background (`take_reindex_wanted`).
    reindex_wanted: bool,
    /// Ctrl+G's Changes view, while it's shown instead of the listing.
    pub changes: Option<ChangesView>,
    /// The Changes view as Enter left it for one of its files, for the
    /// next Ctrl+G to bring back as it was — cursor, commit entered and
    /// all — when it's in the same repo (see `sync_changes`).
    left_changes: Option<ChangesView>,
    /// F3 shows a diff in the readable view rather than git's own (the
    /// setting, or Ctrl+D for the session); kept the same in both panes.
    pub readable_diff: bool,
    /// F3 with the quick view's keyboard has gone from a changed file's
    /// diff to the file itself (Text or Hex): see `preview::diff_request`.
    /// Back to the diff on another file; kept the same in both panes.
    pub show_file: bool,
    /// The first row shown while the wheel has scrolled the list (or the
    /// Changes view) away from its cursor, which may be out of sight then;
    /// `None` for following the cursor as usual. The next key or click
    /// clears it (see `App::end_wheel_scroll`), and the view goes on from
    /// where the wheel left it to bring the cursor back.
    pub wheel_top: Option<usize>,
}

/// What changes when a directory's contents do — its modification time —
/// or when it's been replaced by another one (its device and inode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirStamp {
    modified: Option<std::time::SystemTime>,
    id: (u64, u64),
    /// For an archive file: its length, as a rewrite within one tick of
    /// the clock keeps the modification time.
    len: Option<u64>,
}

impl DirStamp {
    fn of(path: &Path) -> std::io::Result<Self> {
        let meta = fs::metadata(path)?;
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let id = (0, 0);
        Ok(DirStamp {
            modified: meta.modified().ok(),
            id,
            len: (!meta.is_dir()).then_some(meta.len()),
        })
    }
}

impl Pane {
    pub fn new(cwd: PathBuf, hide_hidden: bool) -> Result<Self> {
        let mut pane = Pane {
            location: Location::Dir(cwd),
            entries: Vec::new(),
            selected: 0,
            hide_hidden,
            marked: HashSet::new(),
            sort_key: SortKey::Name,
            sort_reversed: false,
            view: PaneView::default(),
            expanded: HashSet::new(),
            nested_listed_as: Vec::new(),
            listed_as: None,
            unlisted: false,
            git: Default::default(),
            reindex_wanted: false,
            changes: None,
            left_changes: None,
            readable_diff: true,
            show_file: false,
            wheel_top: None,
        };
        pane.reload()?;
        Ok(pane)
    }

    /// A pane that's never shown, so never lists anything (`pce`'s, behind
    /// the editor): it only says where `cwd` is.
    pub fn unlisted(cwd: PathBuf) -> Self {
        Pane {
            location: Location::Dir(cwd),
            entries: Vec::new(),
            selected: 0,
            hide_hidden: false,
            marked: HashSet::new(),
            sort_key: SortKey::Name,
            sort_reversed: false,
            view: PaneView::default(),
            expanded: HashSet::new(),
            nested_listed_as: Vec::new(),
            listed_as: None,
            unlisted: true,
            git: Default::default(),
            reindex_wanted: false,
            changes: None,
            left_changes: None,
            readable_diff: true,
            show_file: false,
            wheel_top: None,
        }
    }

    /// The directory on disk the pane is in (see `Location::real_dir`).
    pub fn real_dir(&self) -> &Path {
        self.location.real_dir()
    }

    /// The path shown as the pane's title (see `Location::shown`).
    pub fn shown_path(&self) -> PathBuf {
        self.location.shown()
    }

    /// The archive the pane is in, and the directory inside it.
    pub fn archive(&self) -> Option<(&Arc<Archive>, &str)> {
        match &self.location {
            Location::Archive { archive, inner } => Some((archive, inner)),
            Location::Dir(_) => None,
        }
    }

    pub fn in_archive(&self) -> bool {
        self.archive().is_some()
    }

    /// `GitState::poll` for the directory the pane is in. Inside an archive
    /// there's nothing for git to look at: its markers and row go, and come
    /// back on the way out.
    ///
    /// The Changes view follows each new status, and asks for one now and
    /// then while it's open — with the git status setting (`enabled`) off
    /// too: the status is then the view's own, dropped once it closes.
    /// Returns `true` when it had to close because git says there's no
    /// repo here.
    pub fn poll_git(&mut self, enabled: bool) -> bool {
        if self.in_archive() {
            self.changes = None;
        }
        let enabled = (enabled || self.changes.is_some()) && !self.in_archive();
        if self.changes.is_some() && self.git.idle_for(CHANGES_REFRESH) {
            self.git.mark_dirty();
        }
        self.git.poll(self.location.real_dir(), enabled);
        self.sync_changes()
    }

    /// The Changes view brought up to date with the pane's git status;
    /// `true` if it closed for want of one.
    fn sync_changes(&mut self) -> bool {
        let Some(changes) = &mut self.changes else {
            return false;
        };
        // Which repo a view just opened is for is only known once there's
        // a status: the one Enter left in the same repo comes back then,
        // once, to be brought up to date like any other (a commit entered
        // that's been pushed since is left). One for another repo is of
        // no more use.
        if let Some(view) = &self.git.view
            && changes.is_waiting()
            && let Some(left) = self.left_changes.take()
            && left.root() == Some(view.status.root.as_path())
        {
            *changes = left;
        }
        if let Some(view) = &mut changes.commit {
            view.poll();
        }
        match &self.git.view {
            Some(view) => {
                changes.update(&view.status);
                changes.poll_history(self.wheel_top);
                if let Some(follow) = changes.follow.take_if(|f| view.asked_at >= f.since) {
                    changes.resolve_follow(&follow);
                }
                false
            }
            None if self.git.is_waiting() => false,
            None => {
                self.changes = None;
                true
            }
        }
    }

    /// Takes the status the other pane just got, if it's for the same repo
    /// (see `GitState::accept_shared`).
    pub fn share_git(&mut self, shared: &crate::git::PaneGit) {
        if !self.in_archive() && self.git.accept_shared(self.location.real_dir(), shared) {
            self.sync_changes();
        }
    }

    /// Whether the Changes view is shown in place of the listing.
    pub fn in_changes(&self) -> bool {
        self.changes.is_some()
    }

    /// Ctrl+G: the Changes view, from the status there is (or the one on
    /// its way), and a fresh status asked for — even with the git status
    /// setting off, just for the view.
    pub fn open_changes(&mut self) {
        self.changes = Some(ChangesView::default());
        self.git.mark_dirty();
        self.sync_changes();
    }

    /// Back to the listing, as it was. Closed on purpose: the next Ctrl+G
    /// starts afresh, even after a view Enter left.
    pub fn close_changes(&mut self) {
        self.changes = None;
        self.left_changes = None;
    }

    /// Back to the listing for Enter to go to a file: the view is kept,
    /// for the next Ctrl+G to come back to. One still waiting for git has
    /// nothing to keep.
    pub fn leave_changes(&mut self) {
        self.left_changes = self.changes.take().filter(|c| !c.is_waiting());
    }

    /// The Changes view's row under the cursor.
    pub fn selected_change(&self) -> Option<&ChangeRow> {
        self.changes.as_ref()?.selected_row()
    }

    /// The repo's top, as git spells it, for the Changes view's paths.
    pub fn repo_root(&self) -> Option<&Path> {
        self.git
            .view
            .as_ref()
            .map(|view| view.status.root.as_path())
    }

    /// The file on disk of the Changes view's row under the cursor (it may
    /// be gone: a deletion), and which group the row is in.
    pub fn selected_change_file(&self) -> Option<(PathBuf, Group)> {
        let row = self.selected_change()?;
        Some((self.repo_root()?.join(row.bare_path()), row.group))
    }

    /// Where the file under the cursor in an unpushed commit is in the
    /// work tree (it may be gone, or another file now), and the commit.
    pub fn selected_commit_file(&self) -> Option<(PathBuf, &Commit)> {
        let (commit, file) = self.changes.as_ref()?.selected_commit_file()?;
        Some((self.repo_root()?.join(&file.path), commit))
    }

    /// Lists the pane's place again. An archive that can't be read any more
    /// sends the pane back to the directory it's in, the cursor on it — and
    /// the error says why.
    pub fn reload(&mut self) -> Result<()> {
        match self.list() {
            Err(err) if self.in_archive() => self.leave_archive(err),
            listed => listed,
        }
    }

    /// Out of an archive that can't be read any more, onto it in the
    /// directory it's in, with `err` saying why.
    pub fn leave_archive(&mut self, err: anyhow::Error) -> Result<()> {
        let name = self
            .shown_path()
            .strip_prefix(self.real_dir())
            .ok()
            .and_then(|rest| rest.components().next())
            .map(|first| first.as_os_str().to_string_lossy().into_owned());
        self.location = Location::Dir(self.real_dir().to_path_buf());
        self.reindex_wanted = false;
        self.list()?;
        if let Some(name) = name {
            self.select_name(&name);
        }
        Err(err.context("Cannot read the archive any more"))
    }

    /// The archive to index again in the background, once (see
    /// `reindex_wanted`).
    pub fn take_reindex_wanted(&mut self) -> Option<PathBuf> {
        if !std::mem::take(&mut self.reindex_wanted) {
            return None;
        }
        self.archive().map(|(archive, _)| archive.path.clone())
    }

    /// A new index of the archive the pane is in has come: listed from
    /// it, the cursor on the same name. Nothing if the pane is elsewhere
    /// by now.
    pub fn replace_archive(&mut self, fresh: Arc<Archive>) -> Result<()> {
        match &mut self.location {
            Location::Archive { archive, .. } if archive.path == fresh.path => *archive = fresh,
            _ => return Ok(()),
        }
        self.reload_keeping_selection()
    }

    /// `reload` without a way out of an archive: an error leaves the
    /// entries as they were. In the tree, the open directories' contents
    /// follow each of them, read again too; one that can't be read any
    /// more (gone, say) is closed — never an error.
    fn list(&mut self) -> Result<()> {
        if self.unlisted {
            return Ok(());
        }
        // Taken before reading, so a change made while reading still shows
        // as one next time.
        self.listed_as = DirStamp::of(self.location.stamp_path()).ok();
        let mut entries = Vec::new();

        let (dirs, files) = match &self.location {
            Location::Dir(path) => {
                if path.parent().is_some() {
                    entries.push(Entry::parent());
                }
                self.read_dir(path, "", 0)?
            }
            // Always a way out, at the archive's top too: back to the
            // directory it's in.
            Location::Archive { .. } => {
                entries.push(Entry::parent());
                self.read_archive()?
            }
        };
        let level = self.sorted(dirs, files);
        self.nested_listed_as.clear();
        if self.tree_active() {
            let root = self.real_dir().to_path_buf();
            let mut open = HashSet::new();
            let mut stamps = Vec::new();
            self.append_tree(&root, level, &mut entries, &mut open, &mut stamps);
            // Open directories elsewhere are kept for coming back to; under
            // this one, only those still there and shown.
            self.expanded
                .retain(|dir| !dir.starts_with(&root) || open.contains(dir));
            self.nested_listed_as = stamps;
        } else {
            entries.extend(level);
        }

        self.entries = entries;
        self.git.mark_dirty();
        if self.selected >= self.entries.len() {
            self.selected = self.entries.len().saturating_sub(1);
        }
        if !self.marked.is_empty() {
            let names: HashSet<&str> = self.entries.iter().map(|e| e.name.as_str()).collect();
            self.marked.retain(|m| names.contains(m.as_str()));
        }
        Ok(())
    }

    /// Directories first, then files, each sorted as the pane is.
    fn sorted(&self, mut dirs: Vec<Entry>, mut files: Vec<Entry>) -> Vec<Entry> {
        let key = self.sort_key;
        let descending = self.sort_descending();
        dirs.sort_by(|a, b| compare_entries(a, b, key, descending));
        files.sort_by(|a, b| compare_entries(a, b, key, descending));
        dirs.extend(files);
        dirs
    }

    /// `level`'s rows into `out`, each open directory's own (read now)
    /// after it, and so on down; `open` gets the directories shown open,
    /// `stamps` how they looked.
    fn append_tree(
        &self,
        root: &Path,
        level: Vec<Entry>,
        out: &mut Vec<Entry>,
        open: &mut HashSet<PathBuf>,
        stamps: &mut Vec<(PathBuf, Option<DirStamp>)>,
    ) {
        for entry in level {
            let path = join_rel(root, &entry.name);
            let children = (entry.is_dir && self.expanded.contains(&path))
                .then(|| {
                    let stamp = DirStamp::of(&path).ok();
                    let children = self.read_level(&path, &entry.name, entry.depth + 1).ok()?;
                    Some((stamp, children))
                })
                .flatten();
            out.push(entry);
            if let Some((stamp, children)) = children {
                open.insert(path.clone());
                stamps.push((path, stamp));
                self.append_tree(root, children, out, open, stamps);
            }
        }
    }

    /// The directory at `path` as the tree's rows `depth` deep, named from
    /// the pane's directory (`rel` is the directory's own), sorted.
    fn read_level(&self, path: &Path, rel: &str, depth: usize) -> Result<Vec<Entry>> {
        let (dirs, files) = self.read_dir(path, rel, depth)?;
        Ok(self.sorted(dirs, files))
    }

    fn read_dir(&self, dir: &Path, rel: &str, depth: usize) -> Result<(Vec<Entry>, Vec<Entry>)> {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in fs::read_dir(dir)? {
            // Skip entries we can't stat (e.g. broken symlinks, permission
            // issues on a single item) instead of failing the whole listing.
            let Ok(entry) = entry else { continue };
            let name = entry.file_name().to_string_lossy().to_string();
            // The hidden check always uses the entry's own (non-following)
            // metadata: a reparse point like a Windows compatibility
            // junction transparently forwards a followed stat to its
            // target's attributes, losing the junction's own Hidden flag.
            let Ok(link_metadata) = entry.metadata() else {
                continue;
            };
            if self.hide_hidden && is_hidden_entry(&name, &link_metadata) {
                continue;
            }
            // Follow symlinks for classification (so a symlink to a
            // directory is treated as a directory, matching `ls -L`);
            // fall back to the link's own metadata for broken symlinks.
            let metadata = fs::metadata(entry.path()).unwrap_or(link_metadata);
            let is_dir = metadata.is_dir();
            let item = Entry {
                name: if rel.is_empty() {
                    name
                } else {
                    format!("{rel}/{name}")
                },
                depth,
                is_dir,
                size: metadata.len(),
                modified: metadata.modified().ok(),
                is_executable: !is_dir && is_executable_file(&entry.path(), &metadata),
            };
            if item.is_dir {
                dirs.push(item);
            } else {
                files.push(item);
            }
        }
        Ok((dirs, files))
    }

    /// The archive's directory, with sizes and dates from its entries. An
    /// archive changed on disk is taken from the cache when it's there as
    /// it is now — otherwise listed as it was, while the app indexes it
    /// again in the background (`take_reindex_wanted`). A directory gone
    /// from it since sends the pane up to the nearest one still there.
    fn read_archive(&mut self) -> Result<(Vec<Entry>, Vec<Entry>)> {
        let Location::Archive { archive, inner } = &mut self.location else {
            return Ok((Vec::new(), Vec::new()));
        };
        if !archive.is_current() {
            match archive::cached(&archive.path) {
                Some(fresh) => *archive = fresh,
                // Gone, or no longer a file: no index of it to wait for.
                None if !fs::metadata(&archive.path)?.is_file() => {
                    anyhow::bail!("{}: not a regular file", archive.path.display())
                }
                None => self.reindex_wanted = true,
            }
        }
        while !archive.is_dir(inner) {
            *inner = archive::parent_of(inner).to_string();
        }
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for item in archive.list(inner).into_iter().flatten() {
            let name = item.name().to_string();
            if self.hide_hidden && name.starts_with('.') {
                continue;
            }
            let entry = Entry {
                name,
                depth: 0,
                is_dir: item.is_dir,
                size: item.size,
                modified: item.modified,
                // Nothing in an archive is run.
                is_executable: false,
            };
            if entry.is_dir {
                dirs.push(entry);
            } else {
                files.push(entry);
            }
        }
        Ok((dirs, files))
    }

    /// Left/Right > Name, Extension, Time, Size (or a click on a column
    /// header): picking the key already in use flips its
    /// direction instead, as in Midnight Commander. The cursor stays on the
    /// same entry rather than the same row.
    pub fn set_sort(&mut self, key: SortKey) -> Result<()> {
        let reversed = self.sort_key == key && !self.sort_reversed;
        self.apply_sort(key, reversed)
    }

    /// Sorts by exactly `key`/`reversed` (e.g. restoring the last
    /// session's sort), keeping the cursor on the same entry.
    pub fn apply_sort(&mut self, key: SortKey, reversed: bool) -> Result<()> {
        self.sort_key = key;
        self.sort_reversed = reversed;
        let selected_name = self.listing_entry().map(|e| e.name.clone());
        self.reload()?;
        if let Some(name) = selected_name {
            self.select_name(&name);
        }
        Ok(())
    }

    /// Select/Unselect Files: marks (or unmarks) every file whose name
    /// matches any of the space- or comma-separated wildcard patterns
    /// (`*`, `?`, case-insensitive). Like Norton Commander, only files —
    /// directories are left as they are. Returns how many changed.
    pub fn mark_matching(&mut self, patterns: &str, select: bool) -> usize {
        let patterns: Vec<String> = patterns
            .split([' ', ','])
            .filter(|p| !p.is_empty())
            .map(str::to_lowercase)
            .collect();
        let mut changed = 0;
        for entry in self.entries.iter().filter(|e| !e.is_dir) {
            let name = entry.leaf().to_lowercase();
            if !patterns
                .iter()
                .any(|pattern| wildcard_match(pattern, &name))
            {
                continue;
            }
            let did_change = if select {
                self.marked.insert(entry.name.clone())
            } else {
                self.marked.remove(&entry.name)
            };
            if did_change {
                changed += 1;
            }
        }
        changed
    }

    /// Invert Selection: flips the mark on every file (directories, as in
    /// Norton Commander, are left alone). Returns how many end up marked.
    pub fn invert_marks(&mut self) -> usize {
        for entry in self.entries.iter().filter(|e| !e.is_dir) {
            if !self.marked.remove(&entry.name) {
                self.marked.insert(entry.name.clone());
            }
        }
        self.marked.len()
    }

    /// Whether the directory has changed since it was listed: one look at
    /// the directory itself (not its files), cheap enough to ask twice a
    /// second. An error means it can't be looked at any more (deleted,
    /// say).
    pub fn changed_on_disk(&self) -> std::io::Result<bool> {
        if self.unlisted {
            return Ok(false);
        }
        if Some(DirStamp::of(self.location.stamp_path())?) != self.listed_as {
            return Ok(true);
        }
        // An open directory of the tree changed, or is gone: only the
        // pane's own being gone is an error.
        Ok(self
            .nested_listed_as
            .iter()
            .any(|(dir, stamp)| DirStamp::of(dir).ok() != *stamp))
    }

    /// The directory shown is gone (deleted or moved away, here or by
    /// another program): goes up to the nearest one still there, as other
    /// file managers do, the cursor on the way back down. Returns where it
    /// went, or `None` when nothing above could be listed either.
    pub fn leave_for_nearest_existing(&mut self) -> Option<PathBuf> {
        let gone = self.shown_path();
        for dir in gone.ancestors().skip(1) {
            if !dir.is_dir() {
                continue;
            }
            let child = gone
                .strip_prefix(dir)
                .ok()
                .and_then(|rest| rest.components().next())
                .map(|first| first.as_os_str().to_string_lossy().into_owned());
            if let Ok(None) =
                self.set_location_selecting(Location::Dir(dir.to_path_buf()), child.as_deref())
            {
                return Some(dir.to_path_buf());
            }
        }
        None
    }

    /// `reload`, with the cursor kept on the same entry rather than the same
    /// row — which, sorted by size or date, a file just written may leave.
    pub fn reload_keeping_selection(&mut self) -> Result<()> {
        let selected_name = self.listing_entry().map(|e| e.name.clone());
        self.reload()?;
        if let Some(name) = selected_name {
            self.select_name(&name);
        }
        Ok(())
    }

    /// Moves the cursor onto the entry called `name`, if it's listed.
    pub fn select_name(&mut self, name: &str) {
        if let Some(idx) = self.entries.iter().position(|e| e.name == name) {
            self.selected = idx;
        }
    }

    /// Whether the current sort runs high-to-low (Z→A, biggest/newest
    /// first).
    pub fn sort_descending(&self) -> bool {
        self.sort_key.descending_by_default() != self.sort_reversed
    }

    /// How the listing is sorted, for the pane title — e.g. "Size↓".
    pub fn sort_indicator(&self) -> String {
        let arrow = if self.sort_descending() {
            '\u{2193}'
        } else {
            '\u{2191}'
        };
        format!("{}{arrow}", self.sort_key.label())
    }

    /// Quick search: the first entry at or after `start` (wrapping around,
    /// or going backwards with `forward == false`) whose name contains
    /// `query`, ignoring case. ".." never matches.
    pub fn find_match(&self, query: &str, start: usize, forward: bool) -> Option<usize> {
        let len = self.entries.len();
        if len == 0 || query.is_empty() || self.in_changes() {
            return None;
        }
        let query = query.to_lowercase();
        (0..len)
            .map(|step| {
                if forward {
                    (start + step) % len
                } else {
                    (start + len - step % len) % len
                }
            })
            .find(|&idx| {
                let entry = &self.entries[idx];
                entry.name != ".." && entry.leaf().to_lowercase().contains(&query)
            })
    }

    /// The entry under the cursor — none while the Changes view is shown
    /// instead: nothing that acts on the selection can then reach the
    /// listing behind it (see `listing_entry`).
    pub fn selected_entry(&self) -> Option<&Entry> {
        if self.in_changes() {
            return None;
        }
        self.listing_entry()
    }

    /// The listing's entry under the cursor, shown or not: for keeping it
    /// there across a reload.
    fn listing_entry(&self) -> Option<&Entry> {
        self.entries.get(self.selected)
    }

    /// Insert: tags/untags the entry under the cursor (a no-op on "..",
    /// which can never be marked, but — matching the original NC — still
    /// steps the cursor down like any other entry) and moves the cursor
    /// down, so repeated presses sweep down through a run of files.
    pub fn toggle_mark_selected(&mut self) {
        if self.selected_entry().is_none() {
            return;
        }
        self.toggle_mark_at(self.selected);
        self.move_down();
    }

    /// Tags or untags the entry on row `idx` (never `..`), the cursor
    /// staying where it is: a right click marks without moving it.
    pub fn toggle_mark_at(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx) else {
            return;
        };
        if entry.name != ".." {
            let name = entry.name.clone();
            if !self.marked.remove(&name) {
                self.marked.insert(name);
            }
        }
    }

    /// The marked entries as `(name, full path)` pairs, in listing order —
    /// the name alone, also for a row deep in the tree, as that's the name
    /// it's copied under. Empty when nothing is tagged — callers fall back
    /// to the entry under the cursor in that case. One inside a marked
    /// directory goes with it, so it isn't listed again.
    ///
    /// Inside an archive there are none: what's in one isn't on disk, so
    /// nothing that works on files there can be pointed at it by mistake.
    /// `archive_items` is what extracting goes by.
    pub fn marked_items(&self) -> Vec<(String, PathBuf)> {
        let Location::Dir(dir) = &self.location else {
            return Vec::new();
        };
        if self.in_changes() {
            return Vec::new();
        }
        let within_marked = |e: &Entry| {
            e.name
                .match_indices('/')
                .any(|(idx, _)| self.marked.contains(&e.name[..idx]))
        };
        self.entries
            .iter()
            .filter(|e| self.marked.contains(&e.name) && !within_marked(e))
            .map(|e| (e.leaf().to_string(), join_rel(dir, &e.name)))
            .collect()
    }

    /// Inside an archive: what F5 extracts — the marked entries, or else
    /// the one under the cursor — as `(name, shown path)` pairs (see
    /// `Location::shown`), which `Archive::inner_of` turns back into paths
    /// in the archive. Empty outside one.
    pub fn archive_items(&self) -> Vec<(String, PathBuf)> {
        if !self.in_archive() {
            return Vec::new();
        }
        let dir = self.shown_path();
        let chosen: Vec<&Entry> = if self.marked.is_empty() {
            self.selected_entry()
                .filter(|e| e.name != "..")
                .into_iter()
                .collect()
        } else {
            self.entries
                .iter()
                .filter(|e| self.marked.contains(&e.name))
                .collect()
        };
        chosen
            .into_iter()
            .map(|e| (e.name.clone(), dir.join(&e.name)))
            .collect()
    }

    pub fn clear_marks(&mut self) {
        self.marked.clear();
    }

    /// `(count, total bytes)` of the marked entries, for the pane's status
    /// line — `None` when nothing is tagged, so the caller falls back to
    /// showing the plain file/dir totals instead. Directory sizes aren't
    /// summed in (a directory's raw metadata length isn't its content
    /// size), matching how the listing itself never shows a byte size for
    /// directories either.
    pub fn marked_summary(&self) -> Option<(usize, u64)> {
        if self.marked.is_empty() {
            return None;
        }
        let mut count = 0usize;
        let mut bytes = 0u64;
        for entry in &self.entries {
            if self.marked.contains(&entry.name) {
                count += 1;
                if !entry.is_dir {
                    bytes += entry.size;
                }
            }
        }
        Some((count, bytes))
    }

    /// `(files, dirs)` in the listing, excluding the ".." pseudo-entry —
    /// the pane's status line default when nothing is marked.
    pub fn totals(&self) -> (usize, usize) {
        let mut files = 0usize;
        let mut dirs = 0usize;
        for entry in &self.entries {
            if entry.name == ".." {
                continue;
            }
            if entry.is_dir {
                dirs += 1;
            } else {
                files += 1;
            }
        }
        (files, dirs)
    }

    /// The filesystem path of the selected entry, or `None` for the ".."
    /// pseudo-entry — and inside an archive, whose entries aren't on disk
    /// (see `marked_items`).
    pub fn selected_path(&self) -> Option<PathBuf> {
        let Location::Dir(dir) = &self.location else {
            return None;
        };
        let entry = self.selected_entry()?;
        if entry.name == ".." {
            None
        } else {
            Some(join_rel(dir, &entry.name))
        }
    }

    /// Where `entry` (a row of the listing, not `..`) is: the pane's
    /// directory joined with its name — for a row below the top of the
    /// tree, its path from there. Inside an archive, the shown path (see
    /// `Location::shown`). Everything that needs a row's path goes by this.
    pub fn entry_path(&self, entry: &Entry) -> PathBuf {
        join_rel(&self.shown_path(), &entry.name)
    }

    /// The directory the row under the cursor is in: the pane's own, or
    /// in the tree the open directory it's listed under. Where MkDir and
    /// New File make what they make.
    pub fn cursor_dir(&self) -> PathBuf {
        let root = self.real_dir().to_path_buf();
        match self.selected_entry() {
            Some(entry) if self.tree_active() && entry.depth > 0 => {
                join_rel(&root, entry.parent_rel())
            }
            _ => root,
        }
    }

    /// Moves the cursor onto the row that is `path`, if it's listed;
    /// `true` if it is.
    pub fn select_path(&mut self, path: &Path) -> bool {
        let Location::Dir(root) = &self.location else {
            return false;
        };
        let Ok(rel) = path.strip_prefix(root) else {
            return false;
        };
        let rel = rel_string(rel);
        match self.entries.iter().position(|e| e.name == rel) {
            Some(idx) if !rel.is_empty() => {
                self.selected = idx;
                true
            }
            _ => false,
        }
    }

    // The tree (Left/Right > Tree).

    /// Whether the listing is a tree: the view says so, and not inside an
    /// archive, which is always listed flat.
    pub fn tree_active(&self) -> bool {
        self.view.tree && !self.in_archive()
    }

    /// Whether the listing is to be laid out in two columns: Brief with
    /// Two Columns on, flat (the tree's indented names keep one column)
    /// and not the Changes view. A pane too narrow for two still draws
    /// one (see `ui::draw_pane`), and the keys go by what's drawn.
    pub fn wants_two_columns(&self) -> bool {
        self.view.brief && self.view.two_columns && !self.tree_active() && !self.in_changes()
    }

    /// Whether the directory row `entry` is shown open.
    pub fn is_expanded(&self, entry: &Entry) -> bool {
        entry.is_dir
            && entry.name != ".."
            && self.tree_active()
            && self
                .expanded
                .contains(&join_rel(self.real_dir(), &entry.name))
    }

    /// Tree on or off, the listing read again. Off, the cursor goes to the
    /// top-level row it was under (marks below the top go with the rows).
    pub fn set_tree(&mut self, on: bool) -> Result<()> {
        let top = self
            .listing_entry()
            .map(|e| e.name.split('/').next().unwrap_or_default().to_string());
        let selected = self.listing_entry().map(|e| e.name.clone());
        self.view.tree = on;
        self.reload()?;
        if let Some(name) = selected.filter(|_| on).or(top) {
            self.select_name(&name);
        }
        Ok(())
    }

    /// Opens the directory on row `idx` in the tree: its contents read now
    /// and listed below it. `Err` says why it couldn't be read.
    pub fn expand_at(&mut self, idx: usize) -> std::result::Result<(), String> {
        let Some(entry) = self.entries.get(idx) else {
            return Ok(());
        };
        if !self.tree_active() || !entry.is_dir || entry.name == ".." || self.is_expanded(entry) {
            return Ok(());
        }
        let path = join_rel(self.real_dir(), &entry.name);
        let stamp = DirStamp::of(&path).ok();
        let children = self
            .read_level(&path, &entry.name, entry.depth + 1)
            .map_err(|err| format!("Cannot open directory: {err:#}"))?;
        self.expanded.insert(path.clone());
        self.nested_listed_as.push((path, stamp));
        if self.selected > idx {
            self.selected += children.len();
        }
        self.entries.splice(idx + 1..idx + 1, children);
        // The new rows' git marks are in the status there is already.
        Ok(())
    }

    /// Closes the open directory on row `idx`: the rows below it go (their
    /// marks too, and the directories open under it are closed as well); a
    /// cursor among them goes onto the directory.
    pub fn collapse_at(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx) else {
            return;
        };
        if !self.is_expanded(entry) {
            return;
        }
        let depth = entry.depth;
        let path = join_rel(self.real_dir(), &entry.name);
        let end = (idx + 1..self.entries.len())
            .find(|&i| self.entries[i].depth <= depth)
            .unwrap_or(self.entries.len());
        for gone in self.entries.drain(idx + 1..end) {
            self.marked.remove(&gone.name);
        }
        if self.selected > idx && self.selected < end {
            self.selected = idx;
        } else if self.selected >= end {
            self.selected -= end - idx - 1;
        }
        self.expanded.retain(|dir| !dir.starts_with(&path));
        self.nested_listed_as
            .retain(|(dir, _)| !dir.starts_with(&path));
    }

    /// A click on the triangle of row `idx`: open, or closed.
    pub fn toggle_expanded_at(&mut self, idx: usize) -> std::result::Result<(), String> {
        match self.entries.get(idx) {
            Some(entry) if self.is_expanded(entry) => {
                self.collapse_at(idx);
                Ok(())
            }
            _ => self.expand_at(idx),
        }
    }

    /// → in the tree: a closed directory opens, an open one takes the
    /// cursor to its first row. Nothing on a file.
    pub fn tree_right(&mut self) -> std::result::Result<(), String> {
        let idx = self.selected;
        let Some(entry) = self.selected_entry() else {
            return Ok(());
        };
        if !self.tree_active() || !entry.is_dir || entry.name == ".." {
            return Ok(());
        }
        if !self.is_expanded(entry) {
            return self.expand_at(idx);
        }
        let depth = entry.depth;
        if self
            .entries
            .get(idx + 1)
            .is_some_and(|next| next.depth > depth)
        {
            self.selected = idx + 1;
        }
        Ok(())
    }

    /// ← in the tree: an open directory closes; anything else takes the
    /// cursor to the directory it's listed under (none at the top).
    pub fn tree_left(&mut self) {
        let idx = self.selected;
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !self.tree_active() {
            return;
        }
        if self.is_expanded(entry) {
            self.collapse_at(idx);
            return;
        }
        let depth = entry.depth;
        if depth == 0 {
            return;
        }
        if let Some(parent) = (0..idx).rev().find(|&i| self.entries[i].depth < depth) {
            self.selected = parent;
        }
    }

    /// A rename or move of `src` to `dest`: directories open under `src`
    /// stay open under `dest`.
    pub fn moved_path(&mut self, src: &Path, dest: &Path) {
        let moved: Vec<PathBuf> = self
            .expanded
            .iter()
            .filter(|dir| dir.starts_with(src))
            .cloned()
            .collect();
        for dir in moved {
            self.expanded.remove(&dir);
            if let Ok(rest) = dir.strip_prefix(src) {
                self.expanded.insert(dest.join(rest));
            }
        }
    }

    /// The git marks of the directory a row is listed in (`parent`, from
    /// the pane's: `""` for its own) — looked up for one below the top of
    /// the tree, so best asked once per directory.
    pub fn dir_marks(&self, parent: &str) -> Option<std::borrow::Cow<'_, crate::git::DirMarks>> {
        use std::borrow::Cow;
        let marks = self.git.marks(self.real_dir())?;
        if parent.is_empty() {
            return Some(Cow::Borrowed(marks));
        }
        let view = self.git.view.as_ref()?;
        Some(Cow::Owned(
            view.status.marks_for(&format!("{}{parent}/", view.prefix)),
        ))
    }

    /// What git says of `entry`, a row at any level of the tree.
    pub fn git_kind_of(&self, entry: &Entry) -> Option<crate::git::Kind> {
        self.dir_marks(entry.parent_rel())?.kind_of(entry.leaf())
    }

    /// The archive file under the cursor, outside archives: what Enter opens
    /// and File > Extract unpacks.
    pub fn selected_archive_file(&self) -> Option<PathBuf> {
        let entry = self.selected_entry()?;
        if entry.is_dir || archive::format_of(&entry.name).is_none() {
            return None;
        }
        self.selected_path()
    }

    /// Inside an archive: the path in it of what the cursor is on — `None`
    /// for ".." at its top, which is the directory on disk.
    pub fn selected_inner(&self) -> Option<(&Arc<Archive>, String)> {
        let (archive, inner) = self.archive()?;
        let entry = self.selected_entry()?;
        if entry.name != ".." {
            return Some((archive, archive::join_inner(inner, &entry.name)));
        }
        (!inner.is_empty()).then(|| (archive, archive::parent_of(inner).to_string()))
    }

    /// The path in the title of the quick view beside this pane, in full:
    /// a change's file in the Changes view (an unpushed commit's, where it
    /// is in the work tree), else the entry under the cursor — or the
    /// directory shown, on `..` or with nothing.
    pub fn preview_title(&self) -> PathBuf {
        match (self.selected_change_file(), self.selected_entry()) {
            (Some((file, _)), _) => file,
            (None, _) if let Some((file, _)) = self.selected_commit_file() => file,
            (None, Some(entry)) if entry.name != ".." => self.entry_path(entry),
            _ => self.shown_path(),
        }
    }

    /// The filesystem path the quick-view preview should show for the
    /// current selection: the parent directory for "..", otherwise the
    /// selected entry itself. Unlike `selected_path`, this resolves ".."
    /// instead of returning `None`, since the preview always has something
    /// to point at.
    ///
    /// Inside an archive this is the shown path (see `Location::shown`):
    /// what the preview is of, not a file to open.
    pub fn preview_target(&self) -> Option<PathBuf> {
        let entry = self.selected_entry()?;
        let dir = self.shown_path();
        if entry.name == ".." {
            Some(dir.parent().unwrap_or(&dir).to_path_buf())
        } else {
            Some(self.entry_path(entry))
        }
    }

    // The cursor moves through the Changes view's rows while it's shown,
    // the keys and the mouse wheel alike.

    pub fn move_up(&mut self) {
        if let Some(changes) = &mut self.changes {
            return changes.step(-1);
        }
        if self.selected > 0 {
            self.selected -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if let Some(changes) = &mut self.changes {
            return changes.step(1);
        }
        if self.selected + 1 < self.entries.len() {
            self.selected += 1;
        }
    }

    /// The cursor on row `idx` of what's shown (a click on it), held to
    /// the last row.
    pub fn select_row(&mut self, idx: usize) {
        if let Some(changes) = &mut self.changes {
            return changes.select(idx);
        }
        self.selected = idx.min(self.entries.len().saturating_sub(1));
    }

    pub fn move_to_top(&mut self) {
        if let Some(changes) = &mut self.changes {
            changes.cursor_to_top();
            return;
        }
        self.selected = 0;
    }

    pub fn move_to_bottom(&mut self) {
        if let Some(changes) = &mut self.changes {
            return changes.step(isize::MAX);
        }
        self.selected = self.entries.len().saturating_sub(1);
    }

    /// PgUp: moves up roughly one screenful (`page` rows).
    pub fn move_page_up(&mut self, page: usize) {
        if let Some(changes) = &mut self.changes {
            return changes.step(-(page.min(isize::MAX as usize) as isize));
        }
        self.selected = self.selected.saturating_sub(page);
    }

    /// PgDown: moves down roughly one screenful (`page` rows).
    pub fn move_page_down(&mut self, page: usize) {
        if let Some(changes) = &mut self.changes {
            return changes.step(page.min(isize::MAX as usize) as isize);
        }
        let last = self.entries.len().saturating_sub(1);
        self.selected = (self.selected + page).min(last);
    }

    /// Switches to `new_path`. Returns `Ok(Some(message))` and leaves the
    /// current directory unchanged if it couldn't be entered (e.g.
    /// permission denied), instead of propagating a fatal error.
    fn set_cwd(&mut self, new_path: PathBuf) -> Result<Option<String>> {
        self.set_location_selecting(Location::Dir(new_path), None)
    }

    /// Like `set_cwd`, but if `select_name` is given and found among the
    /// reloaded entries, selects it instead of defaulting to the top. Used
    /// when navigating up so the cursor lands back on the folder just left,
    /// instead of resetting to the top of the parent listing.
    fn set_location_selecting(
        &mut self,
        location: Location,
        select_name: Option<&str>,
    ) -> Result<Option<String>> {
        let what = match location {
            Location::Dir(_) => "directory",
            Location::Archive { .. } => "archive",
        };
        let previous_location = std::mem::replace(&mut self.location, location);
        let previous_selected = self.selected;
        // Marks belong to the listing they were made in — carrying them by
        // name into a different directory would tag an unrelated file that
        // happens to share a name (e.g. every directory's own ".gitignore"),
        // and silently drop the rest. So a real directory change starts
        // from a clean slate, same as the fresh `Pane` the app boots with.
        let previous_marked = std::mem::take(&mut self.marked);
        let previous_listed_as = self.listed_as;
        self.selected = 0;

        // A failed listing leaves the entries as they were.
        if let Err(err) = self.list() {
            self.location = previous_location;
            self.selected = previous_selected;
            self.marked = previous_marked;
            self.listed_as = previous_listed_as;
            return Ok(Some(format!("Cannot open {what}: {err:#}")));
        }

        if let Some(name) = select_name
            && let Some(index) = self.entries.iter().position(|e| e.name == name)
        {
            self.selected = index;
        }
        // The Changes view is of where the pane was.
        self.changes = None;
        Ok(None)
    }

    /// Enters the selected directory (see `set_cwd` for failure handling).
    pub fn enter_selected(&mut self) -> Result<Option<String>> {
        let Some(entry) = self.selected_entry() else {
            return Ok(None);
        };
        if !entry.is_dir {
            return Ok(None);
        }

        let name = entry.name.clone();
        // Up in the tree: the directory left shows open in its parent.
        if name == ".."
            && self.tree_active()
            && let Location::Dir(dir) = &self.location
        {
            self.expanded.insert(dir.clone());
        }
        let (location, left_name) = match &self.location {
            Location::Dir(dir) if name == ".." => (
                Location::Dir(dir.parent().map_or_else(|| dir.clone(), Path::to_path_buf)),
                dir.file_name().map(|n| n.to_string_lossy().to_string()),
            ),
            Location::Dir(dir) => (Location::Dir(join_rel(dir, &name)), None),
            // Out of the archive's top: back on the archive file.
            Location::Archive { archive, inner } if name == ".." && inner.is_empty() => (
                Location::Dir(self.real_dir().to_path_buf()),
                archive
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string()),
            ),
            Location::Archive { archive, inner } if name == ".." => (
                Location::Archive {
                    archive: Arc::clone(archive),
                    inner: archive::parent_of(inner).to_string(),
                },
                inner.rsplit('/').next().map(str::to_string),
            ),
            Location::Archive { archive, inner } => (
                Location::Archive {
                    archive: Arc::clone(archive),
                    inner: archive::join_inner(inner, &name),
                },
                None,
            ),
        };
        self.set_location_selecting(location, left_name.as_deref())
    }

    /// Enter on an archive file, once it's indexed (see
    /// `App::open_selected`): into it, as into a directory.
    pub fn enter_archive(&mut self, archive: Arc<Archive>) -> Result<Option<String>> {
        self.set_location_selecting(
            Location::Archive {
                archive,
                inner: String::new(),
            },
            None,
        )
    }

    /// Changes directory to `target` (absolute, or relative to the current
    /// directory), resolving `.`/`..`/symlinks where possible. Used by the
    /// command line's built-in `cd` handling (see `set_cwd` for failure
    /// handling).
    ///
    /// Inside an archive a relative `target` starts from the directory in
    /// it, the archive counting as one level: `cd ..` at its top leaves it,
    /// `cd sub` goes into one of its directories.
    pub fn change_dir(&mut self, target: &Path) -> Result<Option<String>> {
        if let Location::Archive { archive, .. } = &self.location
            && !target.is_absolute()
        {
            let wanted = lexical_join(&self.shown_path(), target);
            if let Some(inner) = archive.inner_of(&wanted) {
                if !archive.is_dir(&inner) {
                    return Ok(Some(format!("No such directory in the archive: {inner}")));
                }
                let location = Location::Archive {
                    archive: Arc::clone(archive),
                    inner,
                };
                return self.set_location_selecting(location, None);
            }
            return self.change_dir(&wanted);
        }
        let candidate = if target.is_absolute() {
            target.to_path_buf()
        } else {
            self.real_dir().join(target)
        };
        let new_path = fs::canonicalize(&candidate)
            .map(strip_verbatim_prefix)
            .unwrap_or(candidate);
        self.set_cwd(new_path)
    }
}

/// `base` joined with a row's name, which in the tree is a `/`-separated
/// path from the pane's directory (see `Entry::name`).
fn join_rel(base: &Path, rel: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(rel.split('/').filter(|part| !part.is_empty()));
    path
}

/// A path below the pane's directory as a row's name: `/`-separated.
fn rel_string(rel: &Path) -> String {
    rel.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// `base` joined with `rest`, `.` and `..` taken out by name (an archive
/// can't be asked to resolve them).
fn lexical_join(base: &Path, rest: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = base.to_path_buf();
    for part in rest.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `fs::canonicalize` on Windows always returns a `\\?\`-prefixed "verbatim"
/// path (e.g. `\\?\C:\Users\Piotr`) — harmless to Win32 APIs, but ugly in
/// the prompt and not understood by every external program `cd` might hand
/// the path to. This strips that prefix back to the ordinary form, same as
/// what a plain (non-canonicalized) path would look like. A no-op on other
/// platforms, where `canonicalize` doesn't add such a prefix.
#[cfg(windows)]
pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

#[cfg(not(windows))]
pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_next_page_of_history_is_wanted_a_screenful_from_the_end() {
        // 300 rows, 20 shown: the cursor far up wants nothing yet.
        assert!(!wants_more(0, 0, 300, 20));
        assert!(!wants_more(279, 200, 300, 20));
        assert!(wants_more(280, 200, 300, 20), "the cursor a screenful away");
        assert!(wants_more(299, 280, 300, 20));
        // The wheel scrolled near the end, the cursor left at the top.
        assert!(wants_more(0, 260, 300, 20));
        // Never drawn yet: a screen of one row.
        assert!(!wants_more(0, 0, 100, 0));
        assert!(wants_more(99, 0, 100, 0));
    }

    // Permission bits and symlink creation without elevated privileges are
    // Unix-specific; these three tests don't have a Windows equivalent.
    #[cfg(unix)]
    #[test]
    fn entering_unreadable_directory_shows_message_without_moving() {
        let base = std::env::temp_dir().join("pc_test_pane_noaccess");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let locked = base.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let mut pane = Pane::new(base.clone(), false).unwrap();
        pane.selected = pane
            .entries
            .iter()
            .position(|e| e.name == "locked")
            .unwrap();

        let result = pane.enter_selected().unwrap();

        assert!(result.is_some(), "expected a friendly error message");
        assert_eq!(
            pane.shown_path(),
            base,
            "cwd must not change on failed entry"
        );

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_directory_is_classified_as_a_directory() {
        let base = std::env::temp_dir().join("pc_test_pane_symlink");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("real_dir")).unwrap();
        std::os::unix::fs::symlink(base.join("real_dir"), base.join("link_to_dir")).unwrap();

        let pane = Pane::new(base.clone(), false).unwrap();
        let entry = pane
            .entries
            .iter()
            .find(|e| e.name == "link_to_dir")
            .unwrap();

        assert!(
            entry.is_dir,
            "a symlink to a directory must be classified as a directory"
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn broken_symlink_is_still_listed() {
        let base = std::env::temp_dir().join("pc_test_pane_broken_symlink");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        std::os::unix::fs::symlink(base.join("does_not_exist"), base.join("dangling")).unwrap();

        let pane = Pane::new(base.clone(), false).unwrap();
        assert!(
            pane.entries.iter().any(|e| e.name == "dangling"),
            "a broken symlink should still show up in the listing"
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn change_dir_moves_to_relative_and_absolute_targets() {
        let base = std::env::temp_dir().join("pc_test_pane_change_dir");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();

        let mut pane = Pane::new(base.clone(), false).unwrap();

        let result = pane.change_dir(Path::new("sub")).unwrap();
        assert!(result.is_none());
        assert_eq!(
            pane.shown_path(),
            strip_verbatim_prefix(base.join("sub").canonicalize().unwrap())
        );

        let result = pane.change_dir(&base).unwrap();
        assert!(result.is_none());
        assert_eq!(
            pane.shown_path(),
            strip_verbatim_prefix(base.canonicalize().unwrap())
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn change_dir_to_missing_path_reports_error_without_moving() {
        let base = std::env::temp_dir().join("pc_test_pane_change_dir_missing");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let mut pane = Pane::new(base.clone(), false).unwrap();
        let previous_cwd = pane.shown_path();

        let result = pane.change_dir(Path::new("does_not_exist")).unwrap();

        assert!(result.is_some());
        assert_eq!(pane.shown_path(), previous_cwd);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn hide_hidden_filters_dotfiles_but_keeps_dotdot() {
        let base = std::env::temp_dir().join("pc_test_pane_hidden");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join(".hidden_file"), "").unwrap();
        fs::write(base.join("visible_file"), "").unwrap();

        let pane = Pane::new(base.clone(), true).unwrap();
        assert!(!pane.entries.iter().any(|e| e.name == ".hidden_file"));
        assert!(pane.entries.iter().any(|e| e.name == "visible_file"));
        assert!(pane.entries.iter().any(|e| e.name == ".."));

        let pane = Pane::new(base.clone(), false).unwrap();
        assert!(pane.entries.iter().any(|e| e.name == ".hidden_file"));

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn toggle_mark_selected_tags_and_steps_down_but_skips_dotdot() {
        let base = std::env::temp_dir().join("pc_test_pane_mark");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.txt"), "").unwrap();
        fs::write(base.join("b.txt"), "").unwrap();

        let mut pane = Pane::new(base.clone(), false).unwrap();
        // Entries are ".." (dirs come first, and ".." is always first), then
        // the two files sorted by name.
        pane.selected = 0;
        pane.toggle_mark_selected();
        assert!(pane.marked.is_empty(), "\"..\" must never be markable");
        assert_eq!(
            pane.selected, 1,
            "but the cursor still steps down over it, like any other entry"
        );

        pane.toggle_mark_selected();
        assert!(pane.marked.contains("a.txt"));
        assert_eq!(pane.selected, 2, "marking steps the cursor down");

        pane.toggle_mark_selected();
        assert!(pane.marked.contains("a.txt"));
        assert!(pane.marked.contains("b.txt"));

        let items = pane.marked_items();
        assert_eq!(
            items,
            vec![
                ("a.txt".to_string(), base.join("a.txt")),
                ("b.txt".to_string(), base.join("b.txt")),
            ]
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn reload_drops_marks_for_entries_that_no_longer_exist() {
        let base = std::env::temp_dir().join("pc_test_pane_mark_reload");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.txt"), "").unwrap();
        fs::write(base.join("b.txt"), "").unwrap();

        let mut pane = Pane::new(base.clone(), false).unwrap();
        pane.marked.insert("a.txt".to_string());
        pane.marked.insert("b.txt".to_string());

        fs::remove_file(base.join("a.txt")).unwrap();
        pane.reload().unwrap();

        assert!(!pane.marked.contains("a.txt"));
        assert!(pane.marked.contains("b.txt"));

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn marked_summary_sums_bytes_of_marked_files_only() {
        let base = std::env::temp_dir().join("pc_test_pane_marked_summary");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("subdir")).unwrap();
        fs::write(base.join("a.txt"), "12345").unwrap();
        fs::write(base.join("b.txt"), "1234567890").unwrap();

        let mut pane = Pane::new(base.clone(), false).unwrap();
        assert_eq!(pane.marked_summary(), None, "nothing marked yet");

        pane.marked.insert("a.txt".to_string());
        pane.marked.insert("subdir".to_string());
        let (count, bytes) = pane.marked_summary().unwrap();
        assert_eq!(count, 2, "counts marked dirs too");
        assert_eq!(bytes, 5, "but only sums bytes of marked files");

        let (files, dirs) = pane.totals();
        assert_eq!((files, dirs), (2, 1), "totals() excludes \"..\"");

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn changing_directory_clears_marks_even_when_the_other_dir_has_a_same_named_file() {
        let base = std::env::temp_dir().join("pc_test_pane_mark_dir_change");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join(".gitignore"), "top").unwrap();
        fs::write(base.join("only_here.txt"), "").unwrap();
        // A same-named file in the other directory used to survive the
        // round trip and look "still marked" even though it's a completely
        // different file.
        fs::write(base.join("sub").join(".gitignore"), "nested").unwrap();

        let mut pane = Pane::new(base.clone(), false).unwrap();
        pane.marked.insert(".gitignore".to_string());
        pane.marked.insert("only_here.txt".to_string());

        pane.change_dir(Path::new("sub")).unwrap();
        assert!(
            pane.marked.is_empty(),
            "entering a different directory must not carry marks over by name"
        );

        pane.marked.insert(".gitignore".to_string());
        pane.change_dir(&base).unwrap();
        assert!(
            pane.marked.is_empty(),
            "leaving a directory must not leave stale marks behind either"
        );

        fs::remove_dir_all(&base).unwrap();
    }

    fn sort_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("zdir")).unwrap();
        fs::create_dir_all(dir.join("adir")).unwrap();
        fs::write(dir.join("b.txt"), "12345").unwrap();
        fs::write(dir.join("a.rs"), "1").unwrap();
        fs::write(dir.join("c.md"), "123").unwrap();
        dir
    }

    fn names(pane: &Pane) -> Vec<&str> {
        pane.entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn sorts_by_size_biggest_first_and_flips_when_picked_again() {
        let dir = sort_test_dir("pc_test_sort_size");
        let mut pane = Pane::new(dir.clone(), false).unwrap();
        pane.select_name("c.md");

        pane.set_sort(SortKey::Size).unwrap();
        assert_eq!(
            names(&pane),
            ["..", "adir", "zdir", "b.txt", "c.md", "a.rs"]
        );
        assert_eq!(pane.selected_entry().unwrap().name, "c.md");
        assert_eq!(pane.sort_indicator(), "Size\u{2193}");

        pane.set_sort(SortKey::Size).unwrap();
        assert_eq!(
            names(&pane),
            ["..", "adir", "zdir", "a.rs", "c.md", "b.txt"]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sorts_by_extension_then_name() {
        let dir = sort_test_dir("pc_test_sort_ext");
        let mut pane = Pane::new(dir.clone(), false).unwrap();
        pane.set_sort(SortKey::Extension).unwrap();
        assert_eq!(
            names(&pane),
            ["..", "adir", "zdir", "c.md", "a.rs", "b.txt"]
        );
        pane.set_sort(SortKey::Name).unwrap();
        assert_eq!(
            names(&pane),
            ["..", "adir", "zdir", "a.rs", "b.txt", "c.md"]
        );
        assert_eq!(pane.sort_indicator(), "Name\u{2191}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn find_match_wraps_skips_dotdot_and_goes_both_ways() {
        let dir = sort_test_dir("pc_test_find_match");
        let pane = Pane::new(dir.clone(), false).unwrap();
        // ["..", "adir", "zdir", "a.rs", "b.txt", "c.md"]
        assert_eq!(pane.find_match("DIR", 0, true), Some(1));
        assert_eq!(pane.find_match("dir", 2, true), Some(2));
        assert_eq!(pane.find_match("dir", 3, true), Some(1));
        assert_eq!(pane.find_match("dir", 0, false), Some(2));
        assert_eq!(pane.find_match(".", 0, true), Some(3));
        assert_eq!(pane.find_match("nope", 0, true), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wildcards_match_like_a_shell() {
        assert!(wildcard_match("*", "anything.txt"));
        assert!(wildcard_match("*.txt", "a.txt"));
        assert!(!wildcard_match("*.txt", "a.txt.bak"));
        assert!(wildcard_match("a?c*", "abcdef"));
        assert!(!wildcard_match("a?c", "ac"));
        assert!(wildcard_match("*a*b*", "xxaxxbxx"));
        assert!(wildcard_match("", ""));
    }

    #[test]
    fn select_unselect_and_invert_touch_files_only() {
        let dir = sort_test_dir("pc_test_select_group");
        let mut pane = Pane::new(dir.clone(), false).unwrap();
        // files: a.rs, b.txt, c.md; dirs: adir, zdir
        assert_eq!(pane.mark_matching("*.TXT, *.md", true), 2);
        let mut marked: Vec<_> = pane.marked.iter().cloned().collect();
        marked.sort();
        assert_eq!(marked, ["b.txt", "c.md"]);
        assert_eq!(pane.mark_matching("*.md", false), 1);
        assert_eq!(pane.invert_marks(), 2);
        let mut marked: Vec<_> = pane.marked.iter().cloned().collect();
        marked.sort();
        assert_eq!(marked, ["a.rs", "c.md"]);
        assert_eq!(pane.mark_matching("*", true), 1);
        assert!(!pane.marked.contains("adir"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_changes_view_keeps_its_cursor_on_the_same_path_across_updates() {
        let status = |bytes: &[u8]| Arc::new(crate::git::parse_status(bytes));
        let mut view = ChangesView::default();
        assert!(view.is_waiting());
        view.update(&status(b"1 .M N... 1 1 1 a a a\0? b\0? c\0"));
        assert!(!view.is_waiting());
        view.step(1);
        assert_eq!(view.selected_row().unwrap().path, "b");
        // `a` committed: still on `b`, now the first row.
        view.update(&status(b"? b\0? c\0"));
        assert_eq!(view.selected, 0);
        assert_eq!(view.selected_row().unwrap().path, "b");
        // `b` gone too: the row that took its place.
        view.update(&status(b"? c\0"));
        assert_eq!(view.selected_row().unwrap().path, "c");
        view.update(&status(b""));
        assert_eq!(view.selected_row(), None);
        view.step(-1);
        view.step(isize::MAX);
        assert_eq!(view.selected, 0);
    }

    #[test]
    fn the_changes_cursor_follows_a_staged_file_to_its_new_group() {
        let mut pane = Pane::unlisted(PathBuf::from("/r"));
        let set = |pane: &mut Pane, bytes: &[u8]| {
            pane.git
                .set_view(Path::new("/r"), crate::git::parse_status(bytes), "");
            pane.sync_changes();
        };
        pane.changes = Some(ChangesView::default());
        set(&mut pane, b"1 .M N... 1 1 1 a a a\0? b\0? c\0");
        pane.changes.as_mut().unwrap().step(1);
        assert_eq!(pane.selected_change().unwrap().path, "b");
        pane.changes.as_mut().unwrap().follow = Some(Follow {
            path: "b".into(),
            group: Some(Group::Staged),
            stay: None,
            since: std::time::Instant::now(),
        });
        // `b` staged: its row is now the first, under Staged.
        set(
            &mut pane,
            b"1 .M N... 1 1 1 a a a\x001 A. N... 1 1 1 a a b\0? c\0",
        );
        let row = pane.selected_change().unwrap();
        assert_eq!((row.group, row.path.as_str()), (Group::Staged, "b"));
        assert!(pane.changes.as_ref().unwrap().follow.is_none());
    }

    /// `src/{app/, ui/tests.rs, .hidden, app.rs, big.rs}`, `docs/`,
    /// `Cargo.toml`: a pane on it in the tree.
    fn tree_pane(name: &str) -> (Pane, PathBuf) {
        let dir = crate::fs_ops::test_dir(&format!("pc_tree_{name}"));
        fs::create_dir_all(dir.join("src/app")).unwrap();
        fs::create_dir_all(dir.join("src/ui")).unwrap();
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("src/ui/tests.rs"), "t").unwrap();
        fs::write(dir.join("src/.hidden"), "h").unwrap();
        fs::write(dir.join("src/app.rs"), "a").unwrap();
        fs::write(dir.join("src/big.rs"), "bbbbbbbb").unwrap();
        fs::write(dir.join("Cargo.toml"), "c").unwrap();
        let mut pane = Pane::new(dir.clone(), true).unwrap();
        pane.set_tree(true).unwrap();
        (pane, dir)
    }

    fn at(pane: &mut Pane, name: &str) {
        pane.select_name(name);
        assert_eq!(pane.entries[pane.selected].name, name);
    }

    #[test]
    fn right_opens_a_directory_then_steps_in_and_left_closes_or_goes_up() {
        let (mut pane, dir) = tree_pane("arrows");
        assert_eq!(names(&pane), ["..", "docs", "src", "Cargo.toml"]);
        at(&mut pane, "src");
        pane.tree_right().unwrap();
        // Below it, sorted, hidden files left out as at the top; the rest
        // shifted down; the cursor stays.
        assert_eq!(
            names(&pane),
            [
                "..",
                "docs",
                "src",
                "src/app",
                "src/ui",
                "src/app.rs",
                "src/big.rs",
                "Cargo.toml"
            ]
        );
        assert_eq!(pane.entries[3].depth, 1);
        assert_eq!(pane.entries[3].leaf(), "app");
        assert_eq!(pane.entries[pane.selected].name, "src");
        // Open already: → steps onto its first row.
        pane.tree_right().unwrap();
        assert_eq!(pane.entries[pane.selected].name, "src/app");
        // A file or closed directory: ← goes to the directory above.
        at(&mut pane, "src/big.rs");
        pane.tree_right().unwrap();
        assert_eq!(pane.entries[pane.selected].name, "src/big.rs");
        pane.tree_left();
        assert_eq!(pane.entries[pane.selected].name, "src");
        // ← on an open one closes it; at the top level ← then does nothing.
        pane.tree_left();
        assert_eq!(names(&pane), ["..", "docs", "src", "Cargo.toml"]);
        assert_eq!(pane.entries[pane.selected].name, "src");
        pane.tree_left();
        assert_eq!(pane.entries[pane.selected].name, "src");
        at(&mut pane, "Cargo.toml");
        pane.tree_left();
        assert_eq!(pane.entries[pane.selected].name, "Cargo.toml");
        // Off the tree, ←/→ do nothing.
        pane.set_tree(false).unwrap();
        at(&mut pane, "src");
        pane.tree_right().unwrap();
        assert_eq!(names(&pane), ["..", "docs", "src", "Cargo.toml"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn closing_a_directory_with_the_cursor_inside_puts_it_on_the_directory() {
        let (mut pane, dir) = tree_pane("collapse_cursor");
        at(&mut pane, "src");
        pane.tree_right().unwrap();
        at(&mut pane, "src/ui");
        pane.tree_right().unwrap();
        at(&mut pane, "src/ui/tests.rs");
        pane.toggle_mark_selected();
        assert!(pane.marked.contains("src/ui/tests.rs"));
        assert_eq!(pane.entries[pane.selected].name, "src/app.rs");
        at(&mut pane, "src/ui/tests.rs");
        let src = pane.entries.iter().position(|e| e.name == "src").unwrap();
        pane.collapse_at(src);
        assert_eq!(pane.entries[pane.selected].name, "src");
        // Marks don't stay on rows out of sight, nor do the directories
        // opened under it.
        assert!(pane.marked.is_empty());
        pane.tree_right().unwrap();
        assert!(!names(&pane).contains(&"src/ui/tests.rs"));
        // A cursor below the closed rows stays on its row.
        at(&mut pane, "Cargo.toml");
        pane.collapse_at(src);
        assert_eq!(pane.entries[pane.selected].name, "Cargo.toml");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nested_rows_follow_the_sort_and_the_hidden_setting() {
        let (mut pane, dir) = tree_pane("sort_hidden");
        at(&mut pane, "src");
        pane.tree_right().unwrap();
        pane.set_sort(SortKey::Size).unwrap();
        let level: Vec<&str> = pane
            .entries
            .iter()
            .filter(|e| e.depth == 1)
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(level, ["src/app", "src/ui", "src/big.rs", "src/app.rs"]);
        // The cursor kept on its row.
        assert_eq!(pane.entries[pane.selected].name, "src");
        pane.hide_hidden = false;
        pane.reload_keeping_selection().unwrap();
        assert!(names(&pane).contains(&"src/.hidden"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_reload_keeps_open_directories_the_cursor_and_drops_vanished_ones() {
        let (mut pane, dir) = tree_pane("reload");
        at(&mut pane, "src");
        pane.tree_right().unwrap();
        at(&mut pane, "src/ui");
        pane.tree_right().unwrap();
        at(&mut pane, "docs");
        pane.tree_right().unwrap();
        at(&mut pane, "src/ui/tests.rs");
        assert!(!pane.changed_on_disk().unwrap());
        // A file new in an open directory below: a change to look again at.
        fs::write(dir.join("src/ui/new.rs"), "n").unwrap();
        fs::write(dir.join("docs/readme"), "r").unwrap();
        assert!(pane.changed_on_disk().unwrap());
        pane.reload_keeping_selection().unwrap();
        assert!(names(&pane).contains(&"src/ui/new.rs"));
        assert!(names(&pane).contains(&"docs/readme"));
        assert_eq!(pane.entries[pane.selected].name, "src/ui/tests.rs");
        // An open directory gone: no error, it's just not there.
        fs::remove_dir_all(dir.join("src/ui")).unwrap();
        assert!(pane.changed_on_disk().unwrap());
        pane.reload_keeping_selection().unwrap();
        assert!(!names(&pane).iter().any(|n| n.starts_with("src/ui")));
        // Made again, it comes back closed.
        fs::create_dir_all(dir.join("src/ui")).unwrap();
        fs::write(dir.join("src/ui/x.rs"), "x").unwrap();
        pane.reload().unwrap();
        assert!(names(&pane).contains(&"src/ui"));
        assert!(!names(&pane).contains(&"src/ui/x.rs"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn enter_and_dotdot_keep_the_tree_open_and_the_left_directory_opens_in_its_parent() {
        let (mut pane, dir) = tree_pane("enter_up");
        at(&mut pane, "src");
        pane.tree_right().unwrap();
        at(&mut pane, "src/ui");
        pane.tree_right().unwrap();
        // Enter on a nested directory: it's the pane's now, `ui` still open.
        at(&mut pane, "src");
        pane.selected += 1;
        assert_eq!(pane.entries[pane.selected].name, "src/app");
        at(&mut pane, "src/ui");
        assert_eq!(pane.enter_selected().unwrap(), None);
        assert_eq!(pane.real_dir(), dir.join("src/ui"));
        assert_eq!(names(&pane), ["..", "tests.rs"]);
        // Up: `ui` opens in `src`, the cursor on it.
        pane.selected = 0;
        pane.enter_selected().unwrap();
        assert_eq!(pane.real_dir(), dir.join("src"));
        assert_eq!(pane.entries[pane.selected].name, "ui");
        assert!(names(&pane).contains(&"ui/tests.rs"));
        // Up again: `src` opens too, with `ui` still open inside.
        pane.selected = 0;
        pane.enter_selected().unwrap();
        assert_eq!(pane.entries[pane.selected].name, "src");
        assert!(names(&pane).contains(&"src/ui/tests.rs"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn marks_across_levels_give_real_paths_and_a_marked_directory_takes_its_rows() {
        let (mut pane, dir) = tree_pane("marks");
        at(&mut pane, "src");
        pane.tree_right().unwrap();
        at(&mut pane, "src/ui");
        pane.tree_right().unwrap();
        for name in ["src/ui/tests.rs", "Cargo.toml", "src/big.rs"] {
            let idx = pane.entries.iter().position(|e| e.name == name).unwrap();
            pane.toggle_mark_at(idx);
        }
        assert_eq!(
            pane.marked_items(),
            [
                ("tests.rs".to_string(), dir.join("src/ui/tests.rs")),
                ("big.rs".to_string(), dir.join("src/big.rs")),
                ("Cargo.toml".to_string(), dir.join("Cargo.toml")),
            ]
        );
        // `src` marked too: what's inside goes with it, once.
        let src = pane.entries.iter().position(|e| e.name == "src").unwrap();
        pane.toggle_mark_at(src);
        assert_eq!(
            pane.marked_items(),
            [
                ("src".to_string(), dir.join("src")),
                ("Cargo.toml".to_string(), dir.join("Cargo.toml")),
            ]
        );
        // Select Files and the quick search go by the name alone.
        pane.clear_marks();
        assert_eq!(pane.mark_matching("t*", true), 1);
        assert!(pane.marked.contains("src/ui/tests.rs"));
        let found = pane.find_match("src", 0, true).unwrap();
        assert_eq!(pane.entries[found].name, "src");
        assert_eq!(pane.find_match("ui/", 0, true), None);
        // Tree off: the rows below and their marks go, the cursor on the
        // top-level row it was under.
        at(&mut pane, "src/big.rs");
        pane.set_tree(false).unwrap();
        assert_eq!(pane.entries[pane.selected].name, "src");
        assert!(pane.marked.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn paths_of_nested_rows_and_the_directory_the_cursor_is_in() {
        let (mut pane, dir) = tree_pane("paths");
        assert_eq!(pane.cursor_dir(), dir);
        at(&mut pane, "src");
        pane.tree_right().unwrap();
        assert_eq!(pane.cursor_dir(), dir);
        at(&mut pane, "src/big.rs");
        assert_eq!(pane.selected_path(), Some(dir.join("src/big.rs")));
        assert_eq!(pane.preview_target(), Some(dir.join("src/big.rs")));
        assert_eq!(pane.preview_title(), dir.join("src/big.rs"));
        assert_eq!(pane.cursor_dir(), dir.join("src"));
        // Onto a row by its path; one not shown isn't found.
        assert!(pane.select_path(&dir.join("Cargo.toml")));
        assert!(pane.select_path(&dir.join("src/app")));
        assert_eq!(pane.entries[pane.selected].name, "src/app");
        assert!(!pane.select_path(&dir.join("src/ui/tests.rs")));
        // `select_name` is the top level's: a nested row of the same
        // name doesn't take it.
        fs::write(dir.join("app.rs"), "top").unwrap();
        pane.reload().unwrap();
        pane.select_name("app.rs");
        assert_eq!(pane.entries[pane.selected].depth, 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_archive_is_listed_flat_with_the_tree_on() {
        let (mut pane, dir) = tree_pane("archive_flat");
        assert!(pane.tree_active());
        let zip = dir.join("x.zip");
        crate::archive::tests::zip_with(&zip, &[("d/", b""), ("d/f.txt", b"f")]);
        let archive = crate::archive::open(&zip).unwrap();
        pane.enter_archive(archive).unwrap();
        assert!(!pane.tree_active());
        assert!(pane.view.tree);
        at(&mut pane, "d");
        pane.tree_right().unwrap();
        assert_eq!(names(&pane), ["..", "d"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
