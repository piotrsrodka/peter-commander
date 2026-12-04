//! Git status for the panes: when a pane's directory is inside a git work
//! tree, its entries get a one-letter marker (modified, added, untracked…),
//! ignored ones are dimmed, and the pane's status row names the branch and
//! counts the repo's changes.
//!
//! The model (`RepoStatus`) is repo-wide — every changed path, deleted ones
//! included, keyed by its path from the repo root — so a pane only looks its
//! own entries up in it (`DirMarks`), and a list of all changes can be built
//! on the same data. It comes from `git status`, run on a worker thread per
//! pane (`GitState`), never on the UI thread; anything going wrong there
//! (no git, not a repo, a `.git` directory, a bare repo) just means no
//! markers.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// What happened to a path, in marker precedence order: a directory shows
/// the highest of what's under it (with a deletion under it counting as a
/// modification — see `DirMarks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Untracked,
    Added,
    Renamed,
    Deleted,
    Modified,
    Conflict,
}

impl Kind {
    /// The one-letter marker shown beside the name.
    pub fn marker(self) -> char {
        match self {
            Kind::Untracked => '?',
            Kind::Added => 'A',
            Kind::Renamed => 'R',
            Kind::Deleted => 'D',
            Kind::Modified => 'M',
            Kind::Conflict => 'U',
        }
    }

    /// The counter's name, spelled out for `n` of them.
    pub fn word(self, n: usize) -> &'static str {
        match self {
            Kind::Untracked => "untracked",
            Kind::Added => "added",
            Kind::Renamed => "renamed",
            Kind::Deleted => "deleted",
            Kind::Modified => "modified",
            Kind::Conflict if n == 1 => "conflict",
            Kind::Conflict => "conflicts",
        }
    }

    /// The order counters are listed in: what needs attention first.
    const COUNTER_ORDER: [Kind; 6] = [
        Kind::Conflict,
        Kind::Modified,
        Kind::Deleted,
        Kind::Renamed,
        Kind::Added,
        Kind::Untracked,
    ];
}

/// One changed path. `index` and `worktree` are git's own two status
/// letters (`.` for unchanged), kept for telling staged from unstaged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: Kind,
    pub index: char,
    pub worktree: char,
    /// Where a renamed or copied path came from.
    pub orig_path: Option<String>,
    /// The object id in the index (empty where there's none): staging a
    /// part of a file that stays `MM` changes this and nothing else.
    pub index_oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Head {
    Branch(String),
    /// Detached HEAD: the commit's short sha.
    Detached(String),
    #[default]
    Unknown,
}

/// The whole repository's status, as of one `git status`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RepoStatus {
    /// The work tree's top directory, as git spells it.
    pub root: PathBuf,
    pub head: Head,
    /// Commits ahead of and behind the upstream (0 without one).
    pub ahead: u32,
    pub behind: u32,
    /// The upstream branch as git names it (`origin/main`), if there's one.
    pub upstream: Option<String>,
    /// Every changed path, from the repo root with `/` separators, deleted
    /// ones included. An untracked directory git collapses into one entry
    /// keeps its trailing `/`.
    pub changes: BTreeMap<String, Change>,
    /// Ignored paths, the same way (a whole ignored directory as `dir/`).
    pub ignored: BTreeSet<String>,
    /// The branch's commits not on its upstream on origin yet, newest
    /// first (see `unpushed`): empty without such an upstream.
    pub unpushed: Vec<Commit>,
    /// The commit HEAD is at (its full hash); `None` before the first
    /// commit. What the Changes view's History is read from.
    pub head_oid: Option<String>,
}

/// A commit, as the Changes view lists one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Commit {
    pub hash: String,
    /// The abbreviated hash, as git abbreviates it here.
    pub short: String,
    /// The first parent, which the commit's changes are against; `None`
    /// for a root commit.
    pub parent: Option<String>,
    /// The first line of the message.
    pub subject: String,
}

impl RepoStatus {
    /// The branch as shown in the pane's status row: `master ↑2 ↓1`, with each
    /// count left out when it's 0 (`with_counts` false leaves both out).
    pub fn branch_label(&self, with_counts: bool) -> Option<String> {
        let mut label = match &self.head {
            Head::Branch(name) => name.clone(),
            Head::Detached(sha) => sha.clone(),
            Head::Unknown => return None,
        };
        if with_counts {
            if self.ahead > 0 {
                label.push_str(&format!(" \u{2191}{}", self.ahead));
            }
            if self.behind > 0 {
                label.push_str(&format!(" \u{2193}{}", self.behind));
            }
        }
        Some(label)
    }

    /// How many paths of each kind changed, repo-wide, in `COUNTER_ORDER`,
    /// kinds with none left out.
    pub fn counts(&self) -> Vec<(Kind, usize)> {
        let mut counts: HashMap<Kind, usize> = HashMap::new();
        for change in self.changes.values() {
            *counts.entry(change.kind).or_default() += 1;
            // A staged removal of a file that's still there: untracked too.
            if change.kind != Kind::Untracked && change.worktree == '?' {
                *counts.entry(Kind::Untracked).or_default() += 1;
            }
        }
        Kind::COUNTER_ORDER
            .into_iter()
            .filter_map(|kind| counts.get(&kind).map(|&n| (kind, n)))
            .collect()
    }

    /// The pane's status row, at most `width` cells: the branch and the
    /// counters, `git: master ↑2 · 5 modified · 2 untracked` (or `git:
    /// master · No changes`). Where that doesn't fit, the `git: ` label
    /// goes first, then the counters go to letters (`5 M · 2 ?`), then
    /// ahead/behind goes, then the branch is cut short with `…`, and last
    /// the counters themselves.
    pub fn status_line(&self, width: usize) -> String {
        let counts = self.counts();
        let counters = |words: bool| {
            if counts.is_empty() {
                return "No changes".to_string();
            }
            let parts: Vec<String> = counts
                .iter()
                .map(|&(kind, n)| {
                    if words {
                        format!("{n} {}", kind.word(n))
                    } else {
                        format!("{n} {}", kind.marker())
                    }
                })
                .collect();
            parts.join(SEPARATOR)
        };
        let join = |branch: &str, counters: &str| format!("{branch}{SEPARATOR}{counters}");
        let short = counters(false);
        let Some(bare) = self.branch_label(false) else {
            let words = counters(true);
            return if words.width() <= width {
                words
            } else {
                truncate(&short, width)
            };
        };
        let full = self.branch_label(true).unwrap_or_else(|| bare.clone());
        let words = join(&full, &counters(true));
        // `git: ` says whose branch it is; it's the first thing to go.
        let fitting = [
            format!("{GIT_PREFIX}{words}"),
            words,
            join(&full, &short),
            join(&bare, &short),
        ]
        .into_iter()
        .find(|line| line.width() <= width);
        if let Some(line) = fitting {
            return line;
        }
        // At least a letter of the branch before its `…`, or none of it.
        let room = width.saturating_sub(SEPARATOR.width() + short.width());
        if room >= 2 {
            join(&truncate(&bare, room), &short)
        } else {
            truncate(&short, width)
        }
    }

    /// What the entries of the directory at `prefix` (from the repo root,
    /// `""` for the root itself or ending in `/`) look like.
    pub fn marks_for(&self, prefix: &str) -> DirMarks {
        let mut marks = DirMarks::default();
        // The directory itself, or one it's in, collapsed into one entry.
        for (idx, _) in prefix.match_indices('/') {
            let ancestor = &prefix[..=idx];
            if self
                .changes
                .get(ancestor)
                .is_some_and(|c| c.kind == Kind::Untracked)
            {
                marks.all_untracked = true;
            }
            if self.ignored.contains(ancestor) {
                marks.all_ignored = true;
            }
        }

        let mut add = |path: &str, kind: Kind| {
            let Some(rest) = path.strip_prefix(prefix) else {
                return;
            };
            let (child, below) = match rest.split_once('/') {
                Some((child, below)) => (child, Some(below)),
                None => (rest, None),
            };
            if child.is_empty() {
                return;
            }
            // Something gone from under a directory changed the directory.
            let kind = match (kind, below) {
                (Kind::Deleted, Some(_)) => Kind::Modified,
                (kind, _) => kind,
            };
            let slot = marks.kinds.entry(child.to_string()).or_insert(kind);
            *slot = (*slot).max(kind);
        };
        for (path, change) in under(&self.changes, prefix) {
            add(path, change.kind);
        }
        // A rename's old name is a deletion where it was.
        for change in self.changes.values() {
            if let Some(orig) = &change.orig_path
                && orig.starts_with(prefix)
                && orig[prefix.len()..].contains('/')
            {
                add(orig, Kind::Deleted);
            }
        }

        for path in self
            .ignored
            .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
        {
            let Some(rest) = path.strip_prefix(prefix) else {
                break;
            };
            let name = rest.strip_suffix('/').unwrap_or(rest);
            if !name.is_empty() && !name.contains('/') {
                marks.ignored.insert(name.to_string());
            }
        }
        marks
    }
}

/// The entries of `map` whose key starts with `prefix`.
fn under<'a, V>(
    map: &'a BTreeMap<String, V>,
    prefix: &'a str,
) -> impl Iterator<Item = (&'a String, &'a V)> {
    map.range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
        .take_while(move |(path, _)| path.starts_with(prefix))
}

/// One directory's entries' git state, by entry name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirMarks {
    kinds: HashMap<String, Kind>,
    ignored: HashSet<String>,
    /// The directory is inside an untracked one: everything here is new.
    all_untracked: bool,
    /// The directory is inside an ignored one.
    all_ignored: bool,
}

impl DirMarks {
    pub fn kind_of(&self, name: &str) -> Option<Kind> {
        if name == ".." {
            return None;
        }
        self.kinds
            .get(name)
            .copied()
            .or(self.all_untracked.then_some(Kind::Untracked))
    }

    pub fn is_ignored(&self, name: &str) -> bool {
        name != ".." && (self.all_ignored || self.ignored.contains(name))
    }
}

/// Labels the branch in the status row, so `master` reads as git's.
pub const GIT_PREFIX: &str = "git: ";

/// Between the branch and each counter in the status row.
pub const SEPARATOR: &str = " \u{b7} ";

/// `text` cut to `width` cells, ending in `…` when anything went.
fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let cells = c.width().unwrap_or(0);
        if used + cells + 1 > width {
            break;
        }
        out.push(c);
        used += cells;
    }
    if width > 0 {
        out.push('\u{2026}');
    }
    out
}

/// `git status --porcelain=v2 -z --branch` output, parsed. Records end in
/// NUL; a rename's (`2 …`) carries its old path as one more NUL-ended
/// field. Paths are from the repo root, with `/` on every platform.
pub fn parse_status(bytes: &[u8]) -> RepoStatus {
    let mut status = RepoStatus::default();
    let mut oid = String::new();
    let mut detached = false;
    let mut fields = bytes.split(|&b| b == 0);
    while let Some(record) = fields.next() {
        let record = String::from_utf8_lossy(record);
        let Some((tag, rest)) = record.split_once(' ') else {
            continue;
        };
        match tag {
            "#" => {
                if let Some(value) = rest.strip_prefix("branch.oid ") {
                    oid = value.to_string();
                } else if let Some(value) = rest.strip_prefix("branch.head ") {
                    if value == "(detached)" {
                        detached = true;
                    } else {
                        status.head = Head::Branch(value.to_string());
                    }
                } else if let Some(value) = rest.strip_prefix("branch.upstream ") {
                    status.upstream = Some(value.to_string());
                } else if let Some(value) = rest.strip_prefix("branch.ab ") {
                    let mut counts = value.split(' ');
                    let ahead = counts.next().and_then(|n| n.strip_prefix('+'));
                    let behind = counts.next().and_then(|n| n.strip_prefix('-'));
                    if let (Some(Ok(ahead)), Some(Ok(behind))) =
                        (ahead.map(str::parse), behind.map(str::parse))
                    {
                        status.ahead = ahead;
                        status.behind = behind;
                    }
                }
            }
            // XY sub mH mI mW hH hI path
            "1" => {
                if let Some(parts) = split_fields(rest, 8) {
                    let (index, worktree) = xy(parts[0]);
                    let change = Change {
                        kind: kind_of(index, worktree, false),
                        index,
                        worktree,
                        orig_path: None,
                        index_oid: parts[6].to_string(),
                    };
                    insert(&mut status.changes, parts[7], change);
                }
            }
            // XY sub mH mI mW hH hI Xscore path, then NUL and the old path.
            "2" => {
                let orig = fields
                    .next()
                    .map(|f| String::from_utf8_lossy(f).into_owned());
                if let Some(parts) = split_fields(rest, 9) {
                    let (index, worktree) = xy(parts[0]);
                    let change = Change {
                        kind: kind_of(index, worktree, true),
                        index,
                        worktree,
                        orig_path: orig,
                        index_oid: parts[6].to_string(),
                    };
                    insert(&mut status.changes, parts[8], change);
                }
            }
            // XY sub m1 m2 m3 mW h1 h2 h3 path
            "u" => {
                if let Some(parts) = split_fields(rest, 10) {
                    let (index, worktree) = xy(parts[0]);
                    let change = Change {
                        kind: Kind::Conflict,
                        index,
                        worktree,
                        orig_path: None,
                        index_oid: String::new(),
                    };
                    insert(&mut status.changes, parts[9], change);
                }
            }
            "?" => {
                let change = Change {
                    kind: Kind::Untracked,
                    index: '?',
                    worktree: '?',
                    orig_path: None,
                    index_oid: String::new(),
                };
                insert(&mut status.changes, rest, change);
            }
            "!" => {
                status.ignored.insert(rest.to_string());
            }
            _ => {}
        }
    }
    if detached {
        status.head = Head::Detached(oid.chars().take(7).collect());
    }
    if !oid.is_empty() && oid != "(initial)" {
        status.head_oid = Some(oid);
    }
    status
}

/// `rest` split into `count` space-separated fields, the last one taking
/// whatever's left (a path may have spaces in it).
fn split_fields(rest: &str, count: usize) -> Option<Vec<&str>> {
    let parts: Vec<&str> = rest.splitn(count, ' ').collect();
    (parts.len() == count && !parts[count - 1].is_empty()).then_some(parts)
}

fn xy(field: &str) -> (char, char) {
    let mut chars = field.chars();
    (chars.next().unwrap_or('.'), chars.next().unwrap_or('.'))
}

/// One tracked path's kind from git's index (`x`) and work tree (`y`)
/// letters; gone beats changed beats renamed beats added.
fn kind_of(x: char, y: char, renamed: bool) -> Kind {
    if x == 'D' || y == 'D' {
        Kind::Deleted
    } else if matches!(x, 'M' | 'T') || matches!(y, 'M' | 'T') {
        Kind::Modified
    } else if renamed {
        Kind::Renamed
    } else if x == 'A' || y == 'A' {
        // `y` for `git add -N` (intent to add).
        Kind::Added
    } else {
        Kind::Modified
    }
}

/// A path listed twice: `git rm --cached` gives both a staged deletion and
/// an untracked file, which become one change — the tracked one, with `?`
/// for its work tree letter, so both show (counted as both too). Otherwise
/// the stronger of the two stays.
fn insert(changes: &mut BTreeMap<String, Change>, path: &str, change: Change) {
    let Some(old) = changes.get_mut(path) else {
        changes.insert(path.to_string(), change);
        return;
    };
    match (old.kind == Kind::Untracked, change.kind == Kind::Untracked) {
        (false, true) => old.worktree = '?',
        (true, false) => {
            *old = Change {
                worktree: '?',
                ..change
            }
        }
        _ if change.kind > old.kind => *old = change,
        _ => {}
    }
}

/// The format `unpushed` asks `git log -z` for: hash, short hash,
/// parents and subject, NUL-separated.
const LOG_FORMAT: &str = "%H%x00%h%x00%P%x00%s";

/// `git log -z --format=LOG_FORMAT` output, parsed: four NUL-separated
/// fields a commit, and a NUL between commits — so fours all through. A
/// root commit has no parents; a merge's first one is what counts.
pub fn parse_log(bytes: &[u8]) -> Vec<Commit> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_suffix('\0').unwrap_or(&text);
    if text.is_empty() {
        return Vec::new();
    }
    let fields: Vec<&str> = text.split('\0').collect();
    let (commits, _) = fields.as_chunks::<4>();
    commits
        .iter()
        .filter_map(|[hash, short, parents, subject]| {
            // Anything git puts between commits besides the NUL.
            let hash = hash.trim_matches('\n');
            (!hash.is_empty()).then(|| Commit {
                hash: hash.to_string(),
                short: short.to_string(),
                parent: parents
                    .split(' ')
                    .next()
                    .filter(|p| !p.is_empty())
                    .map(String::from),
                subject: subject.trim_end_matches('\n').to_string(),
            })
        })
        .collect()
}

/// A commit of the Changes view's History: the commit, and when it was
/// authored (seconds since the Unix epoch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryCommit {
    pub commit: Commit,
    pub time: i64,
}

/// How many commits History asks git for at a time.
pub const HISTORY_PAGE: usize = 100;

/// The format `history` asks `git log -z` for: `LOG_FORMAT`'s fields with
/// the author date (`%at`) before the subject.
const HISTORY_FORMAT: &str = "%H%x00%h%x00%P%x00%at%x00%s";

/// `git log -z --format=HISTORY_FORMAT` output, parsed as `parse_log`
/// parses its own: five fields a commit. A date git can't give is 0.
pub fn parse_history(bytes: &[u8]) -> Vec<HistoryCommit> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_suffix('\0').unwrap_or(&text);
    if text.is_empty() {
        return Vec::new();
    }
    let fields: Vec<&str> = text.split('\0').collect();
    let (commits, _) = fields.as_chunks::<5>();
    commits
        .iter()
        .filter_map(|[hash, short, parents, time, subject]| {
            let hash = hash.trim_matches('\n');
            (!hash.is_empty()).then(|| HistoryCommit {
                commit: Commit {
                    hash: hash.to_string(),
                    short: short.to_string(),
                    parent: parents
                        .split(' ')
                        .next()
                        .filter(|p| !p.is_empty())
                        .map(String::from),
                    subject: subject.trim_end_matches('\n').to_string(),
                },
                time: time.trim().parse().unwrap_or(0),
            })
        })
        .collect()
}

/// Up to `count` commits of `from`'s history (a full hash: HEAD as the
/// status saw it, so pages read later still line up), newest first, the
/// first `skip` left out — every one of them, the unpushed ones too, so a
/// page of fewer than `count` is the last.
pub fn history(
    dir: &Path,
    from: &str,
    skip: usize,
    count: usize,
) -> Result<Vec<HistoryCommit>, String> {
    let format = format!("--format={HISTORY_FORMAT}");
    let skip = format!("--skip={skip}");
    let count = format!("--max-count={count}");
    run_git(
        dir,
        &[
            "log",
            "-z",
            "--no-show-signature",
            &format,
            &skip,
            &count,
            from,
            "--",
        ],
    )
    .map(|output| parse_history(&output))
    .ok_or_else(|| "git log failed".to_string())
}

/// The commits of the branch `status` is on that its upstream doesn't
/// have, newest first — only when that upstream is a branch of origin's
/// that's here (its remote-tracking ref is). Never fetches: it's as of
/// the last fetch or push. Git leaves the ahead count out when the
/// remote-tracking ref is gone, so with none ahead nothing is asked; a
/// local branch as the upstream isn't one of origin's.
fn unpushed(dir: &Path, status: &RepoStatus) -> Vec<Commit> {
    if status.ahead == 0 || !matches!(status.head, Head::Branch(_)) {
        return Vec::new();
    }
    let Some(upstream) = run_git(dir, &["rev-parse", "--symbolic-full-name", "@{upstream}"]) else {
        return Vec::new();
    };
    let upstream = String::from_utf8_lossy(&upstream).trim().to_string();
    if !upstream.starts_with("refs/remotes/origin/") {
        return Vec::new();
    }
    let range = format!("{upstream}..HEAD");
    let format = format!("--format={LOG_FORMAT}");
    run_git(
        dir,
        &["log", "-z", "--no-show-signature", &format, &range, "--"],
    )
    .map(|output| parse_log(&output))
    .unwrap_or_default()
}

/// What `git rev-parse` says about a directory in a work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevParse {
    /// The work tree's top.
    pub root: PathBuf,
    /// The directory's path from it (`""` or ending in `/`).
    pub prefix: String,
    /// Git's own directory for this work tree (`.git`, or where a `.git`
    /// file in a worktree or submodule points), if git said.
    pub git_dir: Option<PathBuf>,
    /// The directory the refs are in, shared by all of a repo's worktrees
    /// — as git gives it, possibly relative to the directory asked about.
    pub common_dir: Option<PathBuf>,
}

/// `git rev-parse --is-inside-work-tree --show-toplevel --absolute-git-dir
/// --git-common-dir --show-prefix` output, or `None` outside a work tree
/// (in `.git`, a bare repo). The prefix comes last as it's the line that
/// may be empty; a git dir missing only means nothing is watched.
pub fn parse_rev_parse(bytes: &[u8]) -> Option<RevParse> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.lines();
    if lines.next()? != "true" {
        return None;
    }
    let root = lines.next().filter(|line| !line.is_empty())?;
    let mut path = || {
        lines
            .next()
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
    };
    let git_dir = path();
    let common_dir = path();
    let prefix = lines.next().unwrap_or("");
    Some(RevParse {
        root: PathBuf::from(root),
        prefix: prefix.to_string(),
        git_dir,
        common_dir,
    })
}

/// A file's modification time and length, or `None` while it isn't there
/// (or can't be looked at) — which compares like any other value, so a
/// file that's missing for good never reads as changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(FileStamp {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }
}

/// Git's own files that change when the status may have — looked at
/// twice a second (a `stat` each, no git run) to tell when to ask git
/// again (`GitState::check_watched`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Watched {
    files: Vec<(PathBuf, Option<FileStamp>)>,
}

impl Watched {
    /// Each of `paths` as it is now, added once.
    fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            if !self.files.iter().any(|(have, _)| *have == path) {
                let stamp = FileStamp::of(&path);
                self.files.push((path, stamp));
            }
        }
    }

    /// Whether any of the files is different from when it was looked at.
    pub fn changed(&self) -> bool {
        self.files
            .iter()
            .any(|(path, stamp)| FileStamp::of(path) != *stamp)
    }
}

/// The files of the git dir (this work tree's) and of the common one (the
/// repo's) that change with what `git status` says, whatever the branch:
/// `index` (`git add`, `git commit`, a checkout), `HEAD` (a checkout or
/// switch), `logs/HEAD` (anything moving HEAD, `reset --soft` too, or a
/// commit on a detached HEAD), and where refs are kept packed.
fn repo_files(git_dir: &Path, common_dir: &Path) -> Vec<PathBuf> {
    vec![
        git_dir.join("index"),
        git_dir.join("HEAD"),
        git_dir.join("logs").join("HEAD"),
        common_dir.join("packed-refs"),
        common_dir.join("reftable").join("tables.list"),
    ]
}

/// The refs a commit, push or fetch moves, for ahead/behind: the
/// branch's own, and its upstream's (a remote-tracking one, or a local
/// branch).
fn ref_files(common_dir: &Path, status: &RepoStatus) -> Vec<PathBuf> {
    let refs = common_dir.join("refs");
    let mut files = Vec::new();
    if let Head::Branch(name) = &status.head {
        files.push(refs.join("heads").join(name));
    }
    if let Some(upstream) = &status.upstream {
        files.push(refs.join("remotes").join(upstream));
        files.push(refs.join("heads").join(upstream));
    }
    files
}

/// Whether `git` can be run at all (`git --version` works), asked once at
/// startup: without it the panes' git features are off.
pub fn available() -> bool {
    can_run("git")
}

fn can_run(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Runs git in `dir`, its output if it worked. Never takes the index lock
/// (`GIT_OPTIONAL_LOCKS=0`), so it can't get in the way of a git command
/// the user is running meanwhile.
fn run_git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// A pane's view of its repository: the repo's status, and its own
/// directory's entries looked up in it.
#[derive(Debug, Clone)]
pub struct PaneGit {
    /// The directory this was asked for; its entries' marks only hold
    /// while the pane is still there.
    pub dir: PathBuf,
    /// That directory's path from the repo root (`""` or ending in `/`).
    pub prefix: String,
    pub status: Arc<RepoStatus>,
    pub marks: DirMarks,
    /// Git's files as they were when this was asked for.
    pub watched: Watched,
    /// When git was asked: of two statuses, the one asked later holds.
    pub asked_at: Instant,
}

/// Everything git says about `dir`, or `None` if it isn't in a work tree
/// (or git isn't there, or fails).
pub fn query(dir: &Path) -> Option<PaneGit> {
    let asked_at = Instant::now();
    let rev = parse_rev_parse(&run_git(
        dir,
        &[
            "rev-parse",
            "--is-inside-work-tree",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
            "--show-prefix",
        ],
    )?)?;
    // Looked at before `git status` runs, so a change made while it runs
    // still shows as one next time.
    let common_dir = rev.common_dir.as_ref().map(|common| dir.join(common));
    let mut watched = Watched::default();
    if let (Some(git_dir), Some(common_dir)) = (&rev.git_dir, &common_dir) {
        watched.add(repo_files(git_dir, common_dir));
    }
    // Untracked files spelled out explicitly: a repo set to hide them
    // (`status.showUntrackedFiles=no`) would hide the ignored ones too.
    let Some(output) = run_git(
        dir,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--ignored=traditional",
            "--untracked-files=normal",
        ],
    ) else {
        crate::logging::log_error(&format!("git status failed in {}", dir.display()));
        return None;
    };
    let mut status = parse_status(&output);
    status.root = rev.root;
    status.unpushed = unpushed(dir, &status);
    // Which refs those are is only known now; a commit made meanwhile
    // changed the index and `logs/HEAD` too, looked at before.
    if let Some(common_dir) = &common_dir {
        watched.add(ref_files(common_dir, &status));
    }
    let marks = status.marks_for(&rev.prefix);
    Some(PaneGit {
        dir: dir.to_path_buf(),
        prefix: rev.prefix,
        status: Arc::new(status),
        marks,
        watched,
        asked_at,
    })
}

/// Whether `dir` or a directory above it holds a `.git` (a directory, or
/// the file a worktree or submodule has) — only a guess; git decides.
pub fn has_dot_git(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

/// Whether a pane moving to `cwd` stays in the work tree at `root`, as far
/// as the file system says, without asking git: both sides resolved
/// (symlinks), and an answer of no whenever that fails.
fn still_in_repo(root: &Path, cwd: &Path) -> bool {
    match (std::fs::canonicalize(root), std::fs::canonicalize(cwd)) {
        (Ok(root), Ok(cwd)) => in_same_work_tree(&root, &cwd, |dir| dir.join(".git").exists()),
        _ => false,
    }
}

/// Whether `cwd` is in the work tree at `root` (both resolved): at or under
/// it, not in a `.git` directory, and with no other repo or submodule
/// between (a directory below `root` that `has_git` says holds a `.git`).
fn in_same_work_tree(root: &Path, cwd: &Path, has_git: impl Fn(&Path) -> bool) -> bool {
    let Ok(rest) = cwd.strip_prefix(root) else {
        return false;
    };
    let mut dir = root.to_path_buf();
    for part in rest.components() {
        if part.as_os_str() == ".git" {
            return false;
        }
        dir.push(part);
        if has_git(&dir) {
            return false;
        }
    }
    true
}

/// A `git status` that's still running, for `dir`.
#[derive(Debug)]
struct Pending {
    dir: PathBuf,
    /// A `.git` in `dir` or above it: most likely a repo, so the status
    /// row waits blank for git's answer instead of flashing the totals.
    looks_like_repo: bool,
    started: Instant,
    handle: JoinHandle<Option<PaneGit>>,
}

/// One that's taken this long is given up on (left to finish by itself),
/// so a hung git can't keep the pane from asking again.
const GIVE_UP_AFTER: Duration = Duration::from_secs(30);

/// A pane's git status: the last one that came, and the one coming.
#[derive(Debug, Default)]
pub struct GitState {
    pub view: Option<PaneGit>,
    /// Asked to look again (the listing was reloaded).
    dirty: bool,
    /// The directory last asked about.
    asked_for: Option<PathBuf>,
    pending: Option<Pending>,
    /// Goes up whenever the repo's status comes out different from the
    /// one before: what's shown from it (a diff) is then out of date.
    pub generation: u64,
    /// When the last `git status` finished.
    finished_at: Option<Instant>,
    /// A status of its own just came, for `take_fresh` to hand on.
    fresh: bool,
}

impl GitState {
    /// Looks again at the next `poll`.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// A status is running, or due at the next `poll`.
    pub fn is_waiting(&self) -> bool {
        self.pending.is_some() || self.dirty
    }

    /// Asks again at the next `poll` when git's files (the index, HEAD,
    /// the branch's ref…) changed since the status there is — a `git add`
    /// or a commit in a terminal, say. Only a few `stat`s; nothing while a
    /// status is on its way anyway. `true` if it's going to ask.
    pub fn check_watched(&mut self) -> bool {
        if self.pending.is_some() || self.dirty {
            return false;
        }
        let changed = self
            .view
            .as_ref()
            .is_some_and(|view| view.watched.changed());
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// The status that came in at the last `poll` (once), for the other
    /// pane to take too if it's in the same repo.
    pub fn take_fresh(&mut self) -> Option<PaneGit> {
        if !std::mem::take(&mut self.fresh) {
            return None;
        }
        self.view.clone()
    }

    /// Takes `shared`, a status the other pane got, when it's for the repo
    /// this pane's status is from and newer — its entries looked up for
    /// this pane's own directory. `cwd` is where the pane is: a status for
    /// a directory left is waiting for its own. `true` if it took it.
    pub fn accept_shared(&mut self, cwd: &Path, shared: &PaneGit) -> bool {
        let Some(view) = &self.view else {
            return false;
        };
        if view.dir != cwd
            || view.status.root != shared.status.root
            || view.asked_at >= shared.asked_at
        {
            return false;
        }
        if *view.status != *shared.status {
            self.generation += 1;
        }
        let prefix = view.prefix.clone();
        self.view = Some(PaneGit {
            dir: view.dir.clone(),
            marks: shared.status.marks_for(&prefix),
            prefix,
            status: Arc::clone(&shared.status),
            watched: shared.watched.clone(),
            asked_at: shared.asked_at,
        });
        true
    }

    /// Nothing running, and the last answer this old (or none yet): for
    /// asking again now and then while the Changes view is open.
    pub fn idle_for(&self, at_least: Duration) -> bool {
        self.pending.is_none() && self.finished_at.is_none_or(|at| at.elapsed() >= at_least)
    }

    /// No status yet, but one is on its way for what looks like a repo.
    pub fn awaiting_repo(&self) -> bool {
        self.view.is_none() && self.pending.as_ref().is_some_and(|p| p.looks_like_repo)
    }

    /// Takes in a finished status and starts another when one's due — for
    /// `cwd`, the pane's directory now. `enabled` false drops it all.
    pub fn poll(&mut self, cwd: &Path, enabled: bool) {
        if !enabled {
            self.view = None;
            self.pending = None;
            self.asked_for = None;
            self.fresh = false;
            // Asked again anyway once it's back on: `asked_for` is gone.
            self.dirty = false;
            return;
        }
        if let Some(pending) = self.pending.take_if(|p| p.handle.is_finished()) {
            let result = pending.handle.join().ok().flatten();
            self.finished_at = Some(Instant::now());
            // One for a directory already left is of no use, nor one older
            // than the status the other pane handed over meanwhile.
            let outdated = self
                .view
                .as_ref()
                .is_some_and(|view| view.asked_at > pending.started);
            if pending.dir == cwd && !outdated {
                let same = match (&self.view, &result) {
                    (Some(old), Some(new)) => old.status == new.status,
                    (None, None) => true,
                    _ => false,
                };
                if !same {
                    self.generation += 1;
                }
                self.fresh = result.is_some();
                self.view = result;
            }
        } else if self
            .pending
            .take_if(|p| p.started.elapsed() > GIVE_UP_AFTER)
            .is_some()
        {
            crate::logging::log_error(&format!("git status in {} gave up", cwd.display()));
        }
        if self.asked_for.as_deref() != Some(cwd) {
            self.dirty = true;
            // Out of the repo: its markers and branch go now, not when the
            // next `git status` comes; within it they stay until then.
            if self
                .view
                .as_ref()
                .is_some_and(|view| !still_in_repo(&view.status.root, cwd))
            {
                self.view = None;
            }
        }
        if self.dirty && self.pending.is_none() {
            self.dirty = false;
            self.asked_for = Some(cwd.to_path_buf());
            let dir = cwd.to_path_buf();
            let handle = thread::spawn(move || query(&dir));
            self.pending = Some(Pending {
                dir: cwd.to_path_buf(),
                looks_like_repo: has_dot_git(cwd),
                started: Instant::now(),
                handle,
            });
        }
    }

    /// The marks for the pane's entries, while it's in the directory they
    /// were looked up for.
    pub fn marks(&self, cwd: &Path) -> Option<&DirMarks> {
        self.view
            .as_ref()
            .filter(|view| view.dir == cwd)
            .map(|view| &view.marks)
    }

    /// For tests: a status as if git had given it.
    #[cfg(test)]
    pub fn set_view(&mut self, dir: &Path, status: RepoStatus, prefix: &str) {
        let marks = status.marks_for(prefix);
        self.view = Some(PaneGit {
            dir: dir.to_path_buf(),
            prefix: prefix.to_string(),
            status: Arc::new(status),
            marks,
            watched: Watched::default(),
            asked_at: Instant::now(),
        });
        self.generation += 1;
        self.asked_for = Some(dir.to_path_buf());
        self.dirty = false;
    }

    /// For tests: the status there is watches `paths`, as they are now.
    #[cfg(test)]
    pub fn watch(&mut self, paths: &[PathBuf]) {
        if let Some(view) = &mut self.view {
            view.watched = Watched::default();
            view.watched.add(paths.iter().cloned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real `git status --porcelain=v2 -z --branch --ignored=traditional`
    /// output (shas shortened), from a repo with a deletion, a rename, an
    /// edit, a staged new file, an untracked directory and file, and
    /// ignored files and directories.
    const SAMPLE: &[u8] = b"# branch.oid 3956b3c82a0ab4488d09df8505f8b85e59b94a52\0\
# branch.head main\0\
# branch.upstream origin/main\0\
# branch.ab +2 -1\0\
1 .D N... 100644 100644 000000 286c5f 286c5f gone.txt\0\
2 R. N... 100644 100644 100644 587be6 587be6 R100 new.txt\0old.txt\0\
1 .M N... 100644 100644 100644 789819 789819 src/a.rs\0\
1 A. N... 000000 100644 100644 000000 b47859 staged.txt\0\
? newdir/\0\
? src/deep/u.rs\0\
! logs/\0\
! src/y.log\0\
! target/\0\
! x.log\0";

    #[test]
    fn parses_branch_and_every_record_kind() {
        let status = parse_status(SAMPLE);
        assert_eq!(status.head, Head::Branch("main".into()));
        assert_eq!((status.ahead, status.behind), (2, 1));
        let kinds: Vec<(&str, Kind)> = status
            .changes
            .iter()
            .map(|(path, change)| (path.as_str(), change.kind))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("gone.txt", Kind::Deleted),
                ("new.txt", Kind::Renamed),
                ("newdir/", Kind::Untracked),
                ("src/a.rs", Kind::Modified),
                ("src/deep/u.rs", Kind::Untracked),
                ("staged.txt", Kind::Added),
            ]
        );
        // The rename's second path didn't desync the records after it.
        assert_eq!(
            status.changes["new.txt"].orig_path.as_deref(),
            Some("old.txt")
        );
        assert!(!status.changes.contains_key("old.txt"));
        assert_eq!(status.changes["src/a.rs"].index_oid, "789819");
        assert_eq!(status.ignored.len(), 4);
        assert!(status.ignored.contains("target/"));
    }

    #[test]
    fn paths_with_spaces_and_conflicts() {
        let bytes = b"# branch.oid abc\0# branch.head dev\0\
1 M. N... 100644 100644 100644 aaa bbb src/b c.rs\0\
u UU N... 100644 100644 100644 100644 h1 h2 h3 a b/c d\0\
2 RM N... 100644 100644 100644 aaa bbb R90 x y\0old name\0";
        let status = parse_status(bytes);
        assert_eq!(status.changes["src/b c.rs"].kind, Kind::Modified);
        assert_eq!(status.changes["a b/c d"].kind, Kind::Conflict);
        let renamed = &status.changes["x y"];
        assert_eq!(renamed.kind, Kind::Modified);
        assert_eq!(renamed.orig_path.as_deref(), Some("old name"));
        assert_eq!((status.ahead, status.behind), (0, 0));
    }

    #[test]
    fn detached_head_shows_the_short_sha() {
        let status = parse_status(b"# branch.oid 8c6c90568e264260ddf\0# branch.head (detached)\0");
        assert_eq!(status.head, Head::Detached("8c6c905".into()));
        assert_eq!(status.branch_label(true).as_deref(), Some("8c6c905"));
    }

    #[test]
    fn a_fresh_repo_and_garbage_dont_trip_it() {
        let status = parse_status(b"# branch.oid (initial)\0# branch.head fresh\0");
        assert_eq!(status.branch_label(true).as_deref(), Some("fresh"));
        let status = parse_status(b"1 .M\0# branch.ab x y\0garbage\0\0?\0");
        assert!(status.changes.is_empty());
        assert_eq!(status.head, Head::Unknown);
        assert_eq!(status.branch_label(true), None);
    }

    #[test]
    fn branch_label_leaves_zero_counts_out() {
        let mut status = parse_status(SAMPLE);
        assert_eq!(
            status.branch_label(true).as_deref(),
            Some("main \u{2191}2 \u{2193}1")
        );
        assert_eq!(status.branch_label(false).as_deref(), Some("main"));
        status.behind = 0;
        assert_eq!(status.branch_label(true).as_deref(), Some("main \u{2191}2"));
    }

    #[test]
    fn counters_come_from_the_whole_repo() {
        let status = parse_status(SAMPLE);
        assert_eq!(
            status.status_line(200),
            "git: main \u{2191}2 \u{2193}1 \u{b7} 1 modified \u{b7} 1 deleted \u{b7} 1 renamed \
             \u{b7} 1 added \u{b7} 2 untracked"
        );
        // No branch known: just the counters.
        assert_eq!(RepoStatus::default().status_line(80), "No changes");
    }

    #[test]
    fn the_status_line_gives_way_on_a_narrow_pane() {
        let status = parse_status(SAMPLE);
        let letters = "1 M \u{b7} 1 D \u{b7} 1 R \u{b7} 1 A \u{b7} 2 ?";
        let words = status.status_line(200);
        assert_eq!(status.status_line(words.width()), words);
        // The `git: ` label goes first…
        let line = status.status_line(words.width() - 1);
        assert_eq!(line, words.strip_prefix("git: ").unwrap());
        // …then letters, still with ahead/behind…
        let line = status.status_line(line.width() - 1);
        assert_eq!(line, format!("main \u{2191}2 \u{2193}1 \u{b7} {letters}"));
        // …then without…
        let line = status.status_line(line.width() - 1);
        assert_eq!(line, format!("main \u{b7} {letters}"));
        // …then the branch cut short, down to a letter…
        assert_eq!(
            status.status_line(33),
            format!("ma\u{2026} \u{b7} {letters}")
        );
        assert_eq!(
            status.status_line(32),
            format!("m\u{2026} \u{b7} {letters}")
        );
        // …then the counters alone, and last cut short too.
        assert_eq!(status.status_line(31), letters);
        assert_eq!(status.status_line(10), "1 M \u{b7} 1 D\u{2026}");
        for width in 0..100 {
            assert!(status.status_line(width).width() <= width, "{width}");
        }
    }

    #[test]
    fn a_clean_repo_and_conflicts_in_the_status_line() {
        let clean = parse_status(b"# branch.oid 8c6c90568e264260ddf\0# branch.head (detached)\0");
        assert_eq!(clean.status_line(80), "git: 8c6c905 \u{b7} No changes");
        assert_eq!(clean.status_line(16), "8c\u{2026} \u{b7} No changes");
        let conflicts = parse_status(
            b"# branch.oid abc\0# branch.head dev\0\
u UU N... 1 1 1 1 a a a x.rs\0u UU N... 1 1 1 1 a a a y.rs\0? n\0",
        );
        assert_eq!(
            conflicts.status_line(80),
            "git: dev \u{b7} 2 conflicts \u{b7} 1 untracked"
        );
        assert_eq!(Kind::Conflict.word(1), "conflict");
        // Long branch, wide characters: never past the width.
        let long = parse_status(
            "# branch.oid abc\0# branch.head gałąź-żółć-日本語-feature\0? n\0".as_bytes(),
        );
        for width in 0..60 {
            assert!(long.status_line(width).width() <= width, "{width}");
        }
    }

    #[test]
    fn intent_to_add_is_added() {
        let status = parse_status(b"1 .A N... 000000 000000 100644 000 000 n.rs\0");
        assert_eq!(status.changes["n.rs"].kind, Kind::Added);
    }

    #[test]
    fn a_staged_removal_of_a_kept_file_is_both_deleted_and_untracked() {
        for bytes in [
            &b"1 D. N... 100644 000000 000000 aaa 000 f\0? f\0"[..],
            // `\x31` is the next record's `1`, after the NUL.
            &b"? f\0\x31 D. N... 100644 000000 000000 aaa 000 f\0"[..],
        ] {
            let status = parse_status(bytes);
            let change = &status.changes["f"];
            // The marker stays the deletion; the letters keep both.
            assert_eq!(change.kind, Kind::Deleted);
            assert_eq!((change.index, change.worktree), ('D', '?'));
            assert_eq!(
                status.counts(),
                vec![(Kind::Deleted, 1), (Kind::Untracked, 1)]
            );
        }
    }

    #[test]
    fn marks_at_the_root_roll_directories_up() {
        let marks = parse_status(SAMPLE).marks_for("");
        assert_eq!(marks.kind_of("src"), Some(Kind::Modified));
        assert_eq!(marks.kind_of("newdir"), Some(Kind::Untracked));
        assert_eq!(marks.kind_of("staged.txt"), Some(Kind::Added));
        assert_eq!(marks.kind_of("new.txt"), Some(Kind::Renamed));
        assert_eq!(marks.kind_of("gone.txt"), Some(Kind::Deleted));
        assert_eq!(marks.kind_of("old.txt"), None);
        assert_eq!(marks.kind_of(".."), None);
        assert!(marks.is_ignored("target"));
        assert!(marks.is_ignored("logs"));
        assert!(marks.is_ignored("x.log"));
        // Only ignored deeper down.
        assert!(!marks.is_ignored("src"));
        assert!(!marks.is_ignored(".."));
    }

    #[test]
    fn marks_in_a_subdirectory() {
        let marks = parse_status(SAMPLE).marks_for("src/");
        assert_eq!(marks.kind_of("a.rs"), Some(Kind::Modified));
        assert_eq!(marks.kind_of("deep"), Some(Kind::Untracked));
        assert_eq!(marks.kind_of("b c.rs"), None);
        assert!(marks.is_ignored("y.log"));
        assert!(!marks.is_ignored("a.rs"));
    }

    #[test]
    fn inside_a_collapsed_directory_everything_takes_after_it() {
        let status = parse_status(SAMPLE);
        let marks = status.marks_for("newdir/sub/");
        assert_eq!(marks.kind_of("n"), Some(Kind::Untracked));
        assert!(!marks.is_ignored("n"));
        let marks = status.marks_for("target/debug/");
        assert!(marks.is_ignored("anything"));
        assert_eq!(marks.kind_of("anything"), None);
    }

    #[test]
    fn precedence_conflict_modified_added_untracked() {
        let bytes = b"? d/new\0\
1 A. N... 0 1 1 0 1 d/added\0\
1 .M N... 1 1 1 1 1 d/x/changed\0\
1 .D N... 1 1 0 1 1 e/gone\0\
2 R. N... 1 1 1 1 1 R100 g/moved\0f/before\0\
u UU N... 1 1 1 1 a b c d/y/conflict\0";
        let marks = parse_status(bytes).marks_for("");
        assert_eq!(marks.kind_of("d"), Some(Kind::Conflict));
        // A deletion under a directory reads as a change to it, including
        // where a renamed file went from.
        assert_eq!(marks.kind_of("e"), Some(Kind::Modified));
        assert_eq!(marks.kind_of("f"), Some(Kind::Modified));
        assert_eq!(marks.kind_of("g"), Some(Kind::Renamed));
        let bytes = b"? d/new\0\
1 A. N... 0 1 1 0 1 d/added\0";
        let marks = parse_status(bytes).marks_for("");
        assert_eq!(marks.kind_of("d"), Some(Kind::Added));
    }

    #[test]
    fn leaving_the_work_tree_is_told_by_the_path() {
        let root = Path::new("/home/u/repo");
        let nested = |dir: &Path| dir.ends_with("vendor/lib");
        let inside = |cwd: &str| in_same_work_tree(root, Path::new(cwd), nested);
        assert!(inside("/home/u/repo"));
        assert!(inside("/home/u/repo/src/ui"));
        assert!(inside("/home/u/repo/vendor"));
        // Above it, beside it (a name only starting the same), elsewhere.
        assert!(!inside("/home/u"));
        assert!(!inside("/home/u/repo-old"));
        assert!(!inside("/tmp"));
        // Git's own directory, and a nested repo or submodule.
        assert!(!inside("/home/u/repo/.git"));
        assert!(!inside("/home/u/repo/.git/refs"));
        assert!(!inside("/home/u/repo/vendor/lib"));
        assert!(!inside("/home/u/repo/vendor/lib/src"));
    }

    #[test]
    fn a_dot_git_above_makes_the_pane_wait_for_git() {
        let base = std::env::temp_dir().join("pc_git_awaiting");
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join(".git"), "gitdir: /nowhere").unwrap();
        let plain = base.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(has_dot_git(&repo.join("src")));
        assert!(!has_dot_git(&plain));
        let mut state = GitState::default();
        state.poll(&repo.join("src"), true);
        assert!(state.awaiting_repo());
        let mut state = GitState::default();
        state.poll(&plain, true);
        assert!(!state.awaiting_repo());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn leaving_the_repo_drops_its_status_at_once() {
        let base = std::env::temp_dir().join("pc_git_leave");
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::write(repo.join("sub/.git"), "gitdir: ../.git/modules/sub").unwrap();
        let status = RepoStatus {
            root: repo.clone(),
            head: Head::Branch("main".into()),
            ..RepoStatus::default()
        };
        let mut state = GitState::default();
        // Within the repo, the old status stays until the new one comes.
        state.set_view(&repo, status.clone(), "");
        state.poll(&repo.join("src"), true);
        assert!(state.view.is_some());
        // Out of it, into a submodule, or through a missing path: gone.
        for away in [base.clone(), repo.join("sub"), base.join("gone")] {
            state.set_view(&repo, status.clone(), "");
            state.poll(&away, true);
            assert!(state.view.is_none(), "{}", away.display());
        }
        // A symlink into the repo counts as the repo.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&repo, base.join("link")).unwrap();
            state.set_view(&repo, status, "");
            state.poll(&base.join("link/src"), true);
            assert!(state.view.is_some());
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn rev_parse_inside_and_outside_a_work_tree() {
        let rev = |root: &str, git: Option<&str>, common: Option<&str>, prefix: &str| RevParse {
            root: PathBuf::from(root),
            prefix: prefix.to_string(),
            git_dir: git.map(PathBuf::from),
            common_dir: common.map(PathBuf::from),
        };
        assert_eq!(
            parse_rev_parse(b"true\n/home/u/repo\n/home/u/repo/.git\n../.git\nsrc/\n"),
            Some(rev(
                "/home/u/repo",
                Some("/home/u/repo/.git"),
                Some("../.git"),
                "src/"
            ))
        );
        // A worktree, at its top: its own git dir, the repo's refs.
        assert_eq!(
            parse_rev_parse(
                b"true\nC:/Users/u/wt\nC:/Users/u/repo/.git/worktrees/wt\nC:/Users/u/repo/.git\n\n"
            ),
            Some(rev(
                "C:/Users/u/wt",
                Some("C:/Users/u/repo/.git/worktrees/wt"),
                Some("C:/Users/u/repo/.git"),
                ""
            ))
        );
        // No git dir said: a status still, nothing watched.
        assert_eq!(
            parse_rev_parse(b"true\n/r\n"),
            Some(rev("/r", None, None, ""))
        );
        // Inside `.git`, or a bare repo.
        assert_eq!(parse_rev_parse(b"false\n\n"), None);
        assert_eq!(parse_rev_parse(b""), None);
    }

    #[test]
    fn the_watched_files_are_the_index_head_and_the_refs() {
        let git = Path::new("/r/.git/worktrees/wt");
        let common = Path::new("/r/.git");
        let files = repo_files(git, common);
        for want in [
            git.join("index"),
            git.join("HEAD"),
            git.join("logs").join("HEAD"),
            common.join("packed-refs"),
        ] {
            assert!(files.contains(&want), "{}", want.display());
        }
        let mut status = parse_status(SAMPLE);
        assert_eq!(
            ref_files(common, &status),
            [
                common.join("refs/heads").join("main"),
                common.join("refs/remotes").join("origin/main"),
                common.join("refs/heads").join("origin/main"),
            ]
        );
        // Detached, no upstream: no ref of a branch to watch.
        status.head = Head::Detached("abc1234".into());
        status.upstream = None;
        assert!(ref_files(common, &status).is_empty());
    }

    /// A scratch directory with a fake git dir in it.
    fn fake_git_dir(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(".git/logs")).unwrap();
        std::fs::write(base.join(".git/index"), "one").unwrap();
        std::fs::write(base.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        base
    }

    #[test]
    fn a_watched_file_changing_appearing_or_going_is_a_change() {
        let base = fake_git_dir("pc_git_watched");
        let git = base.join(".git");
        let mut watched = Watched::default();
        watched.add(repo_files(&git, &git));
        // Missing ones (packed-refs, logs/HEAD) stay missing: no change.
        assert!(!watched.changed());
        assert!(!watched.changed());
        // A longer index (the same clock tick would keep its time).
        std::fs::write(git.join("index"), "two!").unwrap();
        assert!(watched.changed());
        let mut watched = Watched::default();
        watched.add(repo_files(&git, &git));
        std::fs::write(git.join("logs/HEAD"), "x").unwrap();
        assert!(watched.changed(), "appeared");
        let mut watched = Watched::default();
        watched.add(repo_files(&git, &git));
        std::fs::remove_file(git.join("HEAD")).unwrap();
        assert!(watched.changed(), "went");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_changed_index_asks_git_again() {
        let base = fake_git_dir("pc_git_index_changed");
        let mut state = GitState::default();
        let status = RepoStatus {
            root: base.clone(),
            ..RepoStatus::default()
        };
        state.set_view(&base, status, "");
        state.watch(&[base.join(".git/index")]);
        state.poll(&base, true);
        assert!(!state.check_watched());
        assert!(!state.is_pending(), "nothing changed: no git run");
        std::fs::write(base.join(".git/index"), "changed").unwrap();
        assert!(state.check_watched());
        state.poll(&base, true);
        assert!(state.is_pending());
        // While that one runs, no other.
        assert!(!state.check_watched());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// A status for `dir`, as if git had been asked at `asked_at`.
    fn view_at(dir: &Path, status: &Arc<RepoStatus>, prefix: &str, asked_at: Instant) -> PaneGit {
        PaneGit {
            dir: dir.to_path_buf(),
            prefix: prefix.to_string(),
            marks: status.marks_for(prefix),
            status: Arc::clone(status),
            watched: Watched::default(),
            asked_at,
        }
    }

    #[test]
    fn a_newer_status_from_the_other_pane_is_taken_for_this_ones_directory() {
        let root = PathBuf::from("/home/u/repo");
        let old = Arc::new(RepoStatus {
            root: root.clone(),
            ..parse_status(b"# branch.head main\0")
        });
        let new = Arc::new(RepoStatus {
            root: root.clone(),
            ..parse_status(b"# branch.head main\0? src/deep/u.rs\0")
        });
        let src = root.join("src");
        let start = Instant::now();
        let mut state = GitState {
            view: Some(view_at(&src, &old, "src/", start)),
            ..GitState::default()
        };
        // Older, or from another repo, or for a directory left: not taken.
        let shared = view_at(&root, &new, "", start);
        assert!(!state.accept_shared(&src, &shared));
        let later = start + Duration::from_millis(5);
        let other = Arc::new(RepoStatus {
            root: PathBuf::from("/home/u/other"),
            ..(*new).clone()
        });
        assert!(!state.accept_shared(&src, &view_at(&root, &other, "", later)));
        assert!(!state.accept_shared(&root, &view_at(&root, &new, "", later)));
        assert_eq!(state.generation, 0);
        // Newer, same repo: its marks for this pane's own directory.
        assert!(state.accept_shared(&src, &view_at(&root, &new, "", later)));
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.dir, src);
        assert_eq!(view.prefix, "src/");
        assert_eq!(view.marks.kind_of("deep"), Some(Kind::Untracked));
        assert_eq!(state.generation, 1);
        // The same status again changes nothing that's shown.
        let again = later + Duration::from_millis(5);
        assert!(state.accept_shared(&src, &view_at(&root, &new, "", again)));
        assert_eq!(state.generation, 1);
        // And it isn't handed back as this pane's own.
        assert!(state.take_fresh().is_none());
    }

    #[test]
    fn a_status_asked_before_one_taken_from_the_other_pane_is_dropped() {
        let dir = PathBuf::from("/home/u/repo");
        let mine = Arc::new(RepoStatus {
            root: dir.clone(),
            ..parse_status(b"# branch.head old\0")
        });
        let shared = Arc::new(RepoStatus {
            root: dir.clone(),
            ..parse_status(b"# branch.head new\0")
        });
        let started = Instant::now();
        let slow = view_at(&dir, &mine, "", started);
        let mut state = GitState {
            asked_for: Some(dir.clone()),
            view: Some(view_at(
                &dir,
                &shared,
                "",
                started + Duration::from_millis(5),
            )),
            pending: Some(Pending {
                dir: dir.clone(),
                looks_like_repo: true,
                started,
                handle: thread::spawn(move || Some(slow)),
            }),
            ..GitState::default()
        };
        while !state.pending.as_ref().unwrap().handle.is_finished() {
            thread::yield_now();
        }
        state.poll(&dir, true);
        let view = state.view.as_ref().unwrap();
        assert!(Arc::ptr_eq(&view.status, &shared));
        assert!(state.take_fresh().is_none());
    }

    #[test]
    fn a_program_that_isnt_there_cant_be_run() {
        assert!(!can_run("pc-test-no-such-program"));
    }

    #[test]
    fn the_log_gives_hash_short_hash_first_parent_and_subject() {
        // As `git log -z --format=LOG_FORMAT` gives it: a merge, a commit
        // with a unicode subject, and a root commit (no parents).
        let log = "m1\0m1s\0p1 p2\0Merge branch 'x'\0\
c2\0c2s\0m0\0Zażółć… gęślą jaźń\0\
r0\0r0s\0\0first\0";
        let commits = parse_log(log.as_bytes());
        let commit = |hash: &str, short: &str, parent: Option<&str>, subject: &str| Commit {
            hash: hash.into(),
            short: short.into(),
            parent: parent.map(String::from),
            subject: subject.into(),
        };
        assert_eq!(
            commits,
            [
                commit("m1", "m1s", Some("p1"), "Merge branch 'x'"),
                commit("c2", "c2s", Some("m0"), "Zażółć… gęślą jaźń"),
                commit("r0", "r0s", None, "first"),
            ]
        );
        // Without the last NUL, and nothing at all.
        assert_eq!(parse_log(b"a\0b\0\0s").len(), 1);
        assert!(parse_log(b"").is_empty());
        assert!(parse_log(b"\n").is_empty());
    }

    #[test]
    fn history_log_gives_the_author_date_too() {
        // As `git log -z --format=HISTORY_FORMAT` gives it.
        let log = ["m1", "m1s", "p1 p2", "1700000000", "Merge"]
            .into_iter()
            .chain(["r0", "r0s", "", "bad", "first ż"])
            .map(|field| format!("{field}\0"))
            .collect::<String>();
        let commits = parse_history(log.as_bytes());
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].commit.hash, "m1");
        assert_eq!(commits[0].commit.parent.as_deref(), Some("p1"));
        assert_eq!(commits[0].time, 1_700_000_000);
        assert_eq!(commits[1].commit.subject, "first ż");
        assert_eq!(commits[1].commit.parent, None);
        assert_eq!(commits[1].time, 0, "a date git can't give");
        assert!(parse_history(b"").is_empty());
    }

    #[test]
    fn the_status_keeps_heads_hash_but_none_before_the_first_commit() {
        let status = parse_status(SAMPLE);
        assert_eq!(
            status.head_oid.as_deref(),
            Some("3956b3c82a0ab4488d09df8505f8b85e59b94a52")
        );
        let fresh = parse_status(b"# branch.oid (initial)\0# branch.head fresh\0");
        assert_eq!(fresh.head_oid, None);
    }

    #[test]
    fn history_pages_through_heads_commits_newest_first() {
        use test_repo::*;
        if !has_git() {
            return;
        }
        let name = "pc_git_history";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        let second = commit_all(&work, "second");
        let third = commit_all(&work, "third");
        let page = history(&work, &third, 0, 2).unwrap();
        let hashes: Vec<&str> = page.iter().map(|c| c.commit.hash.as_str()).collect();
        assert_eq!(hashes, [third.as_str(), second.as_str()]);
        assert!(page[0].time > 1_600_000_000);
        let rest = history(&work, &third, 2, 2).unwrap();
        assert_eq!(rest.len(), 1, "fewer than asked: the last page");
        assert_eq!(rest[0].commit.subject, "first");
        assert!(history(&work, "nosuchcommit", 0, 2).is_err());
        remove(name);
    }

    #[test]
    fn unpushed_commits_need_an_upstream_on_origin_that_is_here() {
        use test_repo::*;
        if !has_git() {
            return;
        }
        let name = "pc_git_unpushed";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        // Never pushed: no upstream, no commits listed.
        let unpushed = |work: &Path| query(work).unwrap().status.unpushed.clone();
        assert!(unpushed(&work).is_empty());

        push(&work);
        assert!(unpushed(&work).is_empty(), "all pushed");
        std::fs::write(work.join("b.txt"), "b\n").unwrap();
        let older = commit_all(&work, "Add b");
        std::fs::write(work.join("a.txt"), "changed\n").unwrap();
        let newer = commit_all(&work, "Zmień a… ż");
        let listed = unpushed(&work);
        let hashes: Vec<&str> = listed.iter().map(|c| c.hash.as_str()).collect();
        assert_eq!(hashes, [newer.as_str(), older.as_str()], "newest first");
        assert_eq!(listed[0].subject, "Zmień a… ż");
        assert_eq!(listed[0].parent.as_deref(), Some(older.as_str()));
        assert!(newer.starts_with(&listed[0].short));

        // A detached HEAD has no branch to have pushed.
        git(&work, &["checkout", "-q", "--detach"]);
        assert!(unpushed(&work).is_empty(), "detached");
        git(&work, &["checkout", "-q", "-"]);
        assert_eq!(unpushed(&work).len(), 2);

        // An upstream that's a local branch isn't origin's.
        git(&work, &["branch", "-q", "local-base", "HEAD~2"]);
        git(&work, &["branch", "-q", "--set-upstream-to=local-base"]);
        assert!(unpushed(&work).is_empty(), "local upstream");

        // Back on origin's; then that gone from here (pruned): nothing,
        // and no error.
        let branch = git(&work, &["symbolic-ref", "--short", "HEAD"]);
        let tracking = format!("origin/{branch}");
        git(&work, &["branch", "-q", "--set-upstream-to", &tracking]);
        assert_eq!(unpushed(&work).len(), 2);
        git(
            &work,
            &["update-ref", "-d", &format!("refs/remotes/{tracking}")],
        );
        let status = query(&work).unwrap().status;
        assert_eq!(status.upstream.as_deref(), Some(tracking.as_str()));
        assert!(status.unpushed.is_empty(), "tracking ref gone");
        remove(name);
    }
}

/// For tests elsewhere too: real repos made with git, each with a bare
/// "origin" beside it, for what only git itself can tell.
#[cfg(test)]
pub mod test_repo {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    /// Whether git can be run here; a test without it says so and skips.
    pub fn has_git() -> bool {
        let found = super::available();
        if !found {
            eprintln!("skipped: no git in PATH");
        }
        found
    }

    /// Runs `git -C dir args`, its output trimmed; the test fails if git
    /// does.
    pub fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Everything in the work tree committed as `message`, whoever the
    /// user is and whatever their hooks and signing are; the new hash.
    pub fn commit_all(dir: &Path, message: &str) -> String {
        git(dir, &["add", "-A"]);
        git(
            dir,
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
                message,
            ],
        );
        git(dir, &["rev-parse", "HEAD"])
    }

    /// A fresh `<temp>/<name>/work` repo with `files` in its first commit
    /// and `<temp>/<name>/origin.git` as its origin, not pushed to yet (no
    /// upstream). The work tree's path.
    pub fn with_origin(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let base = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        let origin = base.join("origin.git");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare"]);
        git(&work, &["init", "-q"]);
        // Byte for byte as written, on Windows too.
        git(&work, &["config", "core.autocrlf", "false"]);
        git(
            &work,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        for (path, text) in files {
            let file = work.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        commit_all(&work, "first");
        work
    }

    /// A clone of `<temp>/<name>/origin.git` as `<temp>/<name>/<as_name>`,
    /// committing as `with_origin`'s does: another work tree pushing to
    /// the same origin. Its path.
    pub fn clone_origin(name: &str, as_name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(name);
        let clone = base.join(as_name);
        let origin = base.join("origin.git");
        git(
            &base,
            &[
                "clone",
                "-q",
                &origin.to_string_lossy(),
                &clone.to_string_lossy(),
            ],
        );
        git(&clone, &["config", "core.autocrlf", "false"]);
        clone
    }

    /// The branch pushed to origin, which becomes its upstream.
    pub fn push(work: &Path) {
        git(work, &["push", "-q", "-u", "origin", "HEAD"]);
    }

    /// `<temp>/<name>`, once a test is done with it.
    pub fn remove(name: &str) {
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(name));
    }
}
