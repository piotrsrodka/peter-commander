//! The git side of the Changes view (Ctrl+G) and of F3's diffs: the repo's
//! changes grouped as VS Code's Source Control groups them, the `git diff`
//! to run for one of them, and the diff's lines sorted into what they are
//! (file headers, hunk headers, added, removed, context) for colouring.
//!
//! All of it is pure, on `RepoStatus` and on the bytes git gives, except
//! `run`, which the preview calls on a thread of its own.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git::{Commit, Kind, RepoStatus};

/// The groups the Changes view lists, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    /// In the index: what a commit would take.
    Staged,
    /// Changed in the work tree since the index (conflicts too).
    Changes,
    /// New files git doesn't track.
    Untracked,
}

impl Group {
    pub const ALL: [Group; 3] = [Group::Staged, Group::Changes, Group::Untracked];

    pub fn title(self) -> &'static str {
        match self {
            Group::Staged => "Staged",
            Group::Changes => "Changes",
            Group::Untracked => "Untracked",
        }
    }
}

/// One row of the Changes view: a path in one group. A file changed both in
/// the index and after it (`MM`) has a row in each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    pub group: Group,
    /// From the repo root, `/`-separated; an untracked directory git
    /// collapsed into one entry keeps its trailing `/`.
    pub path: String,
    /// Where a renamed or copied path came from, on the row that renamed it.
    pub orig_path: Option<String>,
    /// The status letter shown: M, A, D, R, C, U or ?.
    pub letter: char,
    /// For the letter's colour, as the panel's markers have it.
    pub kind: Kind,
}

impl ChangeRow {
    /// The path without a directory's trailing `/`.
    pub fn bare_path(&self) -> &str {
        self.path.strip_suffix('/').unwrap_or(&self.path)
    }

    /// The diff F3 shows for this row.
    pub fn diff_kind(&self) -> DiffKind {
        match self.group {
            Group::Staged => DiffKind::Staged,
            Group::Changes => DiffKind::Worktree,
            Group::Untracked => DiffKind::Untracked,
        }
    }
}

/// A letter of git's for a path that changed: what the row shows, and the
/// marker kind its colour comes from.
fn letter_of(code: char) -> (char, Kind) {
    match code {
        'A' => ('A', Kind::Added),
        'D' => ('D', Kind::Deleted),
        'R' => ('R', Kind::Renamed),
        'C' => ('C', Kind::Added),
        // M, T (type change) and anything new.
        _ => ('M', Kind::Modified),
    }
}

/// The Changes view's rows: Staged, then Changes, then Untracked, each by
/// path. Untracked rows have `?` for both letters, which isn't a staged
/// change; a staged removal of a file still there (`D` with the file
/// untracked again) is a row in Staged and one in Untracked.
pub fn change_rows(status: &RepoStatus) -> Vec<ChangeRow> {
    let mut groups: [Vec<ChangeRow>; 3] = Default::default();
    for (path, change) in &status.changes {
        let row = |group, letter: char, kind, orig: Option<&String>| ChangeRow {
            group,
            path: path.clone(),
            orig_path: matches!(letter, 'R' | 'C').then(|| orig.cloned()).flatten(),
            letter,
            kind,
        };
        if change.kind == Kind::Conflict {
            groups[1].push(row(Group::Changes, 'U', Kind::Conflict, None));
            continue;
        }
        if !matches!(change.index, '.' | '?') {
            let (letter, kind) = letter_of(change.index);
            groups[0].push(row(Group::Staged, letter, kind, change.orig_path.as_ref()));
        }
        match change.worktree {
            '.' => {}
            '?' => groups[2].push(row(Group::Untracked, '?', Kind::Untracked, None)),
            code => {
                let (letter, kind) = letter_of(code);
                groups[1].push(row(Group::Changes, letter, kind, change.orig_path.as_ref()));
            }
        }
    }
    groups.into_iter().flatten().collect()
}

/// A file an unpushed commit changed, as the Changes view lists it once
/// the commit is entered: what the commit did to it against its first
/// parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFile {
    /// From the repo root, `/`-separated.
    pub path: String,
    /// Where a renamed or copied file came from.
    pub orig_path: Option<String>,
    /// M, A, D, R or C, as in the Changes view.
    pub letter: char,
    pub kind: Kind,
}

/// `git diff-tree -r -z --name-status` output, parsed: a status (`M`,
/// `R100`…) then its path, NUL-separated — two paths, old then new, for a
/// rename or a copy. Paths come as they are, spaces and all.
pub fn parse_name_status(bytes: &[u8]) -> Vec<CommitFile> {
    let text = String::from_utf8_lossy(bytes);
    let mut fields = text.split('\0').map(|field| field.trim_start_matches('\n'));
    let mut files = Vec::new();
    while let Some(code) = fields.next() {
        let Some(first) = code.chars().next() else {
            continue;
        };
        let (letter, kind) = letter_of(first);
        let orig_path = if matches!(letter, 'R' | 'C') {
            fields.next().map(String::from)
        } else {
            None
        };
        let Some(path) = fields.next().filter(|path| !path.is_empty()) else {
            break;
        };
        files.push(CommitFile {
            path: path.to_string(),
            orig_path,
            letter,
            kind,
        });
    }
    files
}

/// The revisions a commit's changes are between, for `git diff-tree`:
/// its first parent and it (a merge's other parents aside), or for a root
/// commit the commit alone with `--root`, against nothing.
fn commit_revs(commit: &Commit) -> Vec<String> {
    match &commit.parent {
        Some(parent) => vec![parent.clone(), commit.hash.clone()],
        None => vec!["--root".to_string(), commit.hash.clone()],
    }
}

/// The files `commit` changed, from git — run off the UI thread (see
/// `pane::CommitView`); git's message if it fails.
pub fn commit_files(root: &Path, commit: &Commit) -> Result<Vec<CommitFile>, String> {
    let mut args = words(&[
        "diff-tree",
        "-r",
        "-z",
        "-M",
        "--name-status",
        "--no-commit-id",
    ]);
    args.extend(commit_revs(commit));
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(&args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("cannot run git: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(match stderr.trim() {
            "" => format!("git diff-tree failed ({})", output.status),
            message => message.to_string(),
        });
    }
    Ok(parse_name_status(&output.stdout))
}

/// The arguments to `git -C <root>` for the diff of `path` (and of where
/// it was renamed from) in `commit`, against its first parent.
pub fn commit_diff_args(commit: &Commit, path: &str, orig_path: Option<&str>) -> Vec<String> {
    let mut args = words(&[
        "-c",
        "core.quotePath=false",
        "diff-tree",
        "-p",
        "-M",
        "--no-commit-id",
        "--no-color",
        "--no-ext-diff",
    ]);
    args.extend(commit_revs(commit));
    args.push("--".into());
    args.extend(orig_path.map(String::from));
    args.push(path.to_string());
    args
}

/// Which diff to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffKind {
    /// The index against HEAD: `git diff --cached`.
    Staged,
    /// The work tree against the index: `git diff`.
    Worktree,
    /// The work tree against HEAD: `git diff HEAD`, for F3 in the listing.
    Head,
    /// A new file, all of it added — read straight from the disk.
    Untracked,
    /// What an unpushed commit (`DiffRequest::commit`) did to the file:
    /// `git diff-tree -p` against its first parent.
    Commit,
}

/// One diff to get: which, of what, in which repo.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiffRequest {
    /// The work tree's top, as git spells it.
    pub root: PathBuf,
    pub kind: DiffKind,
    /// From the repo root, `/`-separated.
    pub path: String,
    /// A rename's old path, so git shows it as one.
    pub orig_path: Option<String>,
    /// The commit a `DiffKind::Commit` diff is of.
    pub commit: Option<Commit>,
}

impl DiffRequest {
    /// The file on disk the diff is of.
    pub fn file(&self) -> PathBuf {
        self.root
            .join(self.path.strip_suffix('/').unwrap_or(&self.path))
    }
}

/// The arguments to `git -C <root>` for `kind` of `path` (and of where it
/// was renamed from). `None` for an untracked file, which git has no diff
/// of: it's read from the disk instead — and for a commit's, which takes
/// the commit (`commit_diff_args`).
pub fn diff_args(kind: DiffKind, path: &str, orig_path: Option<&str>) -> Option<Vec<String>> {
    let mut args: Vec<String> = [
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "-M",
    ]
    .map(String::from)
    .to_vec();
    match kind {
        DiffKind::Staged => args.push("--cached".into()),
        DiffKind::Head => args.push("HEAD".into()),
        DiffKind::Worktree => {}
        DiffKind::Untracked | DiffKind::Commit => return None,
    }
    args.push("--".into());
    // The old path only where the rename is in what's compared: against
    // the index the old name is already gone.
    if kind != DiffKind::Worktree
        && let Some(orig) = orig_path
    {
        args.push(orig.to_string());
    }
    args.push(path.to_string());
    Some(args)
}

/// What F2 or F8 does to a row of the Changes view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    /// F2 on a work-tree change or an untracked file: into the index
    /// (`git add`; a deleted file's removal, a conflict marked resolved).
    Stage,
    /// F2 on a staged one: out of the index, the file on disk as it is.
    Unstage,
    /// F8 on a work-tree change: undone, the file as the index has it (a
    /// deleted one comes back).
    Discard,
    /// F8 on a staged change to a file HEAD has: the file back as in HEAD,
    /// in the index and on disk.
    DiscardStaged,
    /// F8 on a staged file HEAD doesn't have (added, copied, a rename's new
    /// name): it goes to the trash (or for good), then out of the index; a
    /// rename's old file comes back as in HEAD. `git restore --source=HEAD`
    /// would delete such a file outright, never to the trash.
    DropNew,
    /// F8 on an untracked file or directory: to the trash (or for good).
    DeleteUntracked,
}

impl RowAction {
    /// The F-key tile's and the confirm button's word.
    pub fn label(self) -> &'static str {
        match self {
            RowAction::Stage => "Stage",
            RowAction::Unstage => "Unstage",
            RowAction::Discard | RowAction::DiscardStaged => "Discard",
            RowAction::DropNew | RowAction::DeleteUntracked => "Delete",
        }
    }

    /// It deletes a file (as F8 does elsewhere, per the trash setting).
    pub fn deletes_file(self) -> bool {
        matches!(self, RowAction::DropNew | RowAction::DeleteUntracked)
    }

    /// The group the row's file is most likely in afterwards, for the
    /// cursor to follow it there: F2 moves it between groups.
    pub fn lands_in(self, row: &ChangeRow) -> Option<Group> {
        match self {
            RowAction::Stage => Some(Group::Staged),
            RowAction::Unstage if row.letter == 'A' => Some(Group::Untracked),
            RowAction::Unstage => Some(Group::Changes),
            _ => None,
        }
    }
}

/// What F2 does to `row`: staged, out of the index; else into it.
pub fn stage_action(row: &ChangeRow) -> RowAction {
    match row.group {
        Group::Staged => RowAction::Unstage,
        Group::Changes | Group::Untracked => RowAction::Stage,
    }
}

/// What F8 does to `row`, or why it does nothing — the note to show. A
/// work-tree change is only undone where `git restore` does just that: a
/// modified or deleted file. A file added with `git add -N` would come out
/// empty, a rename in the work tree is two paths, and a conflict has no
/// version in the index to go back to.
pub fn discard_action(row: &ChangeRow) -> Result<RowAction, String> {
    let path = row.bare_path();
    match (row.group, row.letter) {
        (Group::Untracked, _) => Ok(RowAction::DeleteUntracked),
        (Group::Staged, 'A' | 'C' | 'R') => Ok(RowAction::DropNew),
        (Group::Staged, _) => Ok(RowAction::DiscardStaged),
        (Group::Changes, 'M' | 'D') => Ok(RowAction::Discard),
        (Group::Changes, 'U') => Err(format!(
            "{path} has a merge conflict: resolve it in the file (F2 then stages it), \
             or in a terminal with git checkout --ours (or --theirs) -- {path}"
        )),
        (Group::Changes, 'A') => Err(format!(
            "{path} was added with git add -N: discarding would empty it. \
             F2 stages it; git rm --cached -- {path} makes it untracked again"
        )),
        (Group::Changes, _) => Err(format!(
            "{path} is renamed in the work tree: F2 stages the rename, \
             or git restore in a terminal undoes it"
        )),
    }
}

fn words(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| word.to_string()).collect()
}

/// The `git -C <root>` commands, one after another, that do `action` to
/// `row` (for `DropNew`, once its file is in the trash); none for an
/// untracked one, which only the trash is needed for.
///
/// A file HEAD doesn't have leaves the index by `git rm --cached`, which
/// also works before the first commit (`git restore --staged` needs a
/// HEAD); `-f` because it refuses a file changed since it was added,
/// though only the index is touched. A rename's both paths go together,
/// or its old one would stay staged as deleted.
pub fn action_commands(row: &ChangeRow, action: RowAction) -> Vec<Vec<String>> {
    let path = row.bare_path().to_string();
    let orig = row.orig_path.clone().filter(|_| row.letter == 'R');
    let with_paths = |mut args: Vec<String>, paths: &[Option<String>]| {
        args.extend(paths.iter().flatten().cloned());
        args
    };
    let back_to_head = words(&["restore", "--staged", "--worktree", "--source=HEAD", "--"]);
    let rm_cached = words(&["rm", "--cached", "-f", "-q", "--"]);
    match action {
        RowAction::DeleteUntracked => Vec::new(),
        RowAction::Stage => vec![with_paths(words(&["add", "--"]), &[Some(path), orig])],
        RowAction::Unstage if row.letter == 'A' => vec![with_paths(rm_cached, &[Some(path)])],
        RowAction::Unstage => vec![with_paths(
            words(&["restore", "--staged", "--"]),
            &[Some(path), orig],
        )],
        RowAction::Discard => vec![with_paths(
            words(&["restore", "--worktree", "--"]),
            &[Some(path)],
        )],
        RowAction::DiscardStaged => vec![with_paths(back_to_head, &[Some(path)])],
        RowAction::DropNew => {
            let mut commands = vec![with_paths(rm_cached, &[Some(path)])];
            if orig.is_some() {
                commands.push(with_paths(back_to_head, &[orig]));
            }
            commands
        }
    }
}

/// Runs `git -C <root> <args>` to change the repo, paths taken literally;
/// git's own message (its stderr, trimmed) if it fails.
pub fn run_action(root: &Path, args: &[String]) -> Result<(), String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("cannot run git: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = stderr.trim();
    Err(if message.is_empty() {
        format!("git failed ({})", output.status)
    } else {
        message.to_string()
    })
}

/// What a diff's line is, for its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineClass {
    /// `diff --git`, `index`, `---`/`+++` and the like, before a hunk.
    FileHeader,
    /// `@@ -1,3 +1,4 @@`.
    Hunk,
    Added,
    Removed,
    Context,
    /// Ours ("Binary file differs", "No differences", a cut) or git's
    /// (`\ No newline at end of file`).
    Note,
}

/// A diff ready to show: its lines and what each one is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiffText {
    pub lines: Vec<String>,
    pub classes: Vec<LineClass>,
}

impl DiffText {
    fn push(&mut self, line: impl Into<String>, class: LineClass) {
        self.lines.push(line.into());
        self.classes.push(class);
    }

    fn note(text: &str) -> Self {
        let mut diff = DiffText::default();
        diff.push(text, LineClass::Note);
        diff
    }
}

/// How much of a diff is shown: the start of a bigger one, with a note.
pub const DIFF_LIMIT: usize = 1024 * 1024;

const CUT_NOTE: &str = "\u{2026} (the rest of the diff is not shown: over 1 MB)";
const BINARY_NOTE: &str = "Binary file differs";

/// Sorts a diff's lines. Which they are depends on where: before a file's
/// first `@@` everything is its header, and after it a removed line that
/// reads `-- x` comes as `--- x`, which only the place tells from a header.
/// A combined diff (`diff --cc`, a conflict) has a column per parent.
pub fn classify(lines: &[String]) -> Vec<LineClass> {
    let mut in_hunk = false;
    // Columns of `+`/`-`/` ` before the text: 1, or 2 in a combined diff.
    let mut columns = 1;
    lines
        .iter()
        .map(|line| {
            if line.starts_with("diff --git ") || line.starts_with("diff --cc ") {
                in_hunk = false;
                columns = if line.starts_with("diff --cc ") { 2 } else { 1 };
                return LineClass::FileHeader;
            }
            if line.starts_with("@@") {
                in_hunk = true;
                return LineClass::Hunk;
            }
            if !in_hunk {
                return LineClass::FileHeader;
            }
            if line.starts_with('\\') {
                return LineClass::Note;
            }
            let marks: String = line.chars().take(columns).collect();
            if marks.contains('+') {
                LineClass::Added
            } else if marks.contains('-') {
                LineClass::Removed
            } else {
                LineClass::Context
            }
        })
        .collect()
}

/// `git diff` output as shown: classified, a binary file's line put as
/// "Binary file differs", nothing at all as "No differences", and a cut
/// one (`truncated`) saying so at the end.
pub fn parse_diff(bytes: &[u8], truncated: bool) -> DiffText {
    let text = String::from_utf8_lossy(bytes);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    // A cut mid-line leaves half a line: it goes.
    if truncated && !text.ends_with('\n') {
        lines.pop();
    }
    if lines.is_empty() && !truncated {
        return DiffText::note("No differences");
    }
    let mut classes = classify(&lines);
    for (line, class) in lines.iter_mut().zip(classes.iter_mut()) {
        if *class == LineClass::FileHeader
            && line.starts_with("Binary files ")
            && line.ends_with(" differ")
        {
            *line = BINARY_NOTE.to_string();
            *class = LineClass::Note;
        }
    }
    let mut diff = DiffText { lines, classes };
    if truncated {
        diff.push(CUT_NOTE, LineClass::Note);
    }
    diff
}

/// A file git doesn't track, as a diff adding all of it: `bytes` its start
/// (`truncated` if there's more), `path` from the repo root.
pub fn untracked_diff(path: &str, bytes: &[u8], truncated: bool) -> DiffText {
    let mut diff = DiffText::default();
    diff.push(format!("new file: {path}"), LineClass::FileHeader);
    if bytes.contains(&0) {
        diff.push(BINARY_NOTE, LineClass::Note);
        return diff;
    }
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut lines: Vec<&str> = text.lines().collect();
    if truncated && !text.ends_with('\n') {
        lines.pop();
    }
    if lines.is_empty() && !truncated {
        diff.push("Empty file", LineClass::Note);
        return diff;
    }
    diff.push(format!("@@ -0,0 +1,{} @@", lines.len()), LineClass::Hunk);
    for line in lines {
        diff.push(format!("+{line}"), LineClass::Added);
    }
    if truncated {
        diff.push(CUT_NOTE, LineClass::Note);
    }
    diff
}

/// `file` (its first `DIFF_LIMIT` bytes) still has a line a merge
/// conflict starts or ends with: `<<<<<<<` or `>>>>>>>`. A file that can't
/// be read, or isn't a regular one, has none.
pub fn has_conflict_markers(file: &Path) -> bool {
    if !std::fs::metadata(file).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Ok((bytes, _)) = std::fs::File::open(file).and_then(|f| read_capped(f, DIFF_LIMIT)) else {
        return false;
    };
    has_marker_line(&bytes)
}

fn has_marker_line(bytes: &[u8]) -> bool {
    bytes
        .split(|&b| b == b'\n')
        .any(|line| line.starts_with(b"<<<<<<<") || line.starts_with(b">>>>>>>"))
}

/// At most `limit` bytes from `read`, and whether there was more.
fn read_capped(read: impl std::io::Read, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buf = Vec::new();
    read.take(limit as u64 + 1).read_to_end(&mut buf)?;
    let truncated = buf.len() > limit;
    buf.truncate(limit);
    Ok((buf, truncated))
}

/// Gets the diff `request` asks for: from git (never taking its index
/// lock, paths taken literally, no colour, no external diff tool), or for
/// an untracked file from the file itself. `git diff HEAD` in a repo with
/// no commit yet fails: the index is all there is to compare with then.
pub fn run(request: &DiffRequest) -> anyhow::Result<DiffText> {
    if request.kind == DiffKind::Commit {
        let Some(commit) = &request.commit else {
            anyhow::bail!("no commit to show the diff of");
        };
        let args = commit_diff_args(commit, &request.path, request.orig_path.as_deref());
        return run_git_diff(&request.root, &args);
    }
    let Some(args) = diff_args(request.kind, &request.path, request.orig_path.as_deref()) else {
        // Only a regular file is read: a pipe would never end.
        let file = request.file();
        if !std::fs::metadata(&file)?.is_file() {
            return Ok(DiffText::note("Not a regular file"));
        }
        let file = std::fs::File::open(file)?;
        let (bytes, truncated) = read_capped(file, DIFF_LIMIT)?;
        return Ok(untracked_diff(&request.path, &bytes, truncated));
    };
    match run_git_diff(&request.root, &args) {
        Err(_) if request.kind == DiffKind::Head => {
            let args = diff_args(
                DiffKind::Staged,
                &request.path,
                request.orig_path.as_deref(),
            )
            .unwrap_or_default();
            run_git_diff(&request.root, &args)
        }
        result => result,
    }
}

fn run_git_diff(root: &Path, args: &[String]) -> anyhow::Result<DiffText> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let read = match child.stdout.take() {
        Some(stdout) => read_capped(stdout, DIFF_LIMIT),
        None => Ok((Vec::new(), false)),
    };
    let (bytes, truncated) = match read {
        Ok(read) => read,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err.into());
        }
    };
    if truncated {
        // The rest isn't wanted: git can stop writing it.
        let _ = child.kill();
        let _ = child.wait();
        return Ok(parse_diff(&bytes, true));
    }
    let status = child.wait()?;
    if !status.success() {
        anyhow::bail!("git diff failed ({status})");
    }
    Ok(parse_diff(&bytes, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::parse_status;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    /// Staged, unstaged, both (`MM`), deleted, renamed (and then edited),
    /// a conflict, an untracked file and directory, and a staged removal of
    /// a file that's still there.
    const STATUS: &[u8] = b"# branch.oid abc\0# branch.head main\0\
1 M. N... 100644 100644 100644 a b staged.rs\0\
1 .M N... 100644 100644 100644 a b src/unstaged.rs\0\
1 MM N... 100644 100644 100644 a b both.rs\0\
1 .D N... 100644 100644 000000 a a gone.rs\0\
1 D. N... 100644 000000 000000 a 0 removed.rs\0\
2 RM N... 100644 100644 100644 a a R100 src/new.rs\0src/old.rs\0\
1 A. N... 000000 100644 100644 0 b added.rs\0\
u UU N... 100644 100644 100644 100644 a b c fight.rs\0\
? notes.txt\0\
? newdir/\0\
? removed.rs\0";

    #[test]
    fn rows_come_in_three_groups_with_mm_in_two() {
        let rows = change_rows(&parse_status(STATUS));
        let got: Vec<(Group, char, &str)> = rows
            .iter()
            .map(|row| (row.group, row.letter, row.path.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (Group::Staged, 'A', "added.rs"),
                (Group::Staged, 'M', "both.rs"),
                (Group::Staged, 'D', "removed.rs"),
                (Group::Staged, 'R', "src/new.rs"),
                (Group::Staged, 'M', "staged.rs"),
                (Group::Changes, 'M', "both.rs"),
                (Group::Changes, 'U', "fight.rs"),
                (Group::Changes, 'D', "gone.rs"),
                (Group::Changes, 'M', "src/new.rs"),
                (Group::Changes, 'M', "src/unstaged.rs"),
                (Group::Untracked, '?', "newdir/"),
                (Group::Untracked, '?', "notes.txt"),
                (Group::Untracked, '?', "removed.rs"),
            ]
        );
        // The rename's old path is on the row that renamed it only.
        let renamed: Vec<_> = rows.iter().filter(|r| r.path == "src/new.rs").collect();
        assert_eq!(renamed[0].orig_path.as_deref(), Some("src/old.rs"));
        assert_eq!(renamed[1].orig_path, None);
        assert_eq!(rows[10].bare_path(), "newdir");
    }

    #[test]
    fn a_clean_repo_has_no_rows() {
        assert!(change_rows(&parse_status(b"# branch.head main\0")).is_empty());
    }

    #[test]
    fn diff_commands_for_each_kind() {
        let base = "-c core.quotePath=false diff --no-color --no-ext-diff -M";
        let args = |kind, orig| diff_args(kind, "src/a b.rs", orig).map(|a| a.join(" "));
        assert_eq!(
            args(DiffKind::Staged, None).unwrap(),
            format!("{base} --cached -- src/a b.rs")
        );
        assert_eq!(
            args(DiffKind::Worktree, None).unwrap(),
            format!("{base} -- src/a b.rs")
        );
        assert_eq!(
            args(DiffKind::Head, None).unwrap(),
            format!("{base} HEAD -- src/a b.rs")
        );
        // A rename shows as one where the old name is in what's compared.
        assert_eq!(
            args(DiffKind::Staged, Some("old.rs")).unwrap(),
            format!("{base} --cached -- old.rs src/a b.rs")
        );
        assert_eq!(
            args(DiffKind::Head, Some("old.rs")).unwrap(),
            format!("{base} HEAD -- old.rs src/a b.rs")
        );
        assert_eq!(
            args(DiffKind::Worktree, Some("old.rs")).unwrap(),
            format!("{base} -- src/a b.rs")
        );
        assert_eq!(args(DiffKind::Untracked, None), None);
    }

    const DIFF: &str = "diff --git a/src/a.rs b/src/a.rs
index 1111111..2222222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,4 +1,4 @@ fn main() {
 keep
--- a removed line that was \"-- a removed line\"
+++ an added line that was \"++ an added line\"
-old
+new
\\ No newline at end of file
diff --git a/b.bin b/b.bin
index 3333333..4444444 100644
Binary files a/b.bin and b/b.bin differ
";

    #[test]
    fn lines_are_classified_by_where_they_are() {
        let diff = parse_diff(DIFF.as_bytes(), false);
        use LineClass::*;
        assert_eq!(
            diff.classes,
            vec![
                FileHeader, FileHeader, FileHeader, FileHeader, Hunk, Context, Removed, Added,
                Removed, Added, Note, FileHeader, FileHeader, Note,
            ]
        );
        assert_eq!(diff.lines[13], "Binary file differs");
        assert_eq!(diff.lines.len(), diff.classes.len());
    }

    #[test]
    fn a_combined_diff_has_two_columns() {
        let text = "diff --cc fight.rs
index 1,2..0
--- a/fight.rs
+++ b/fight.rs
@@@ -1,1 -1,1 +1,5 @@@
++<<<<<<< HEAD
 +ours
- theirs
  both
";
        use LineClass::*;
        assert_eq!(
            classify(&lines(text)),
            vec![
                FileHeader, FileHeader, FileHeader, FileHeader, Hunk, Added, Added, Removed,
                Context
            ]
        );
    }

    #[test]
    fn no_output_and_a_cut_say_so() {
        assert_eq!(parse_diff(b"", false), DiffText::note("No differences"));
        let cut = parse_diff(b"diff --git a/x b/x\n@@ -1 +1 @@\n+whole\n+half", true);
        assert_eq!(
            cut.lines,
            lines("diff --git a/x b/x\n@@ -1 +1 @@\n+whole")
                .into_iter()
                .chain([CUT_NOTE.to_string()])
                .collect::<Vec<_>>()
        );
        assert_eq!(cut.classes.last(), Some(&LineClass::Note));
    }

    #[test]
    fn an_untracked_file_is_all_added() {
        let diff = untracked_diff("notes.txt", b"\xef\xbb\xbfone\ntwo\n", false);
        assert_eq!(
            diff.lines,
            lines("new file: notes.txt\n@@ -0,0 +1,2 @@\n+one\n+two")
        );
        use LineClass::*;
        assert_eq!(diff.classes, vec![FileHeader, Hunk, Added, Added]);
        let binary = untracked_diff("a.bin", b"PK\0\x03", false);
        assert_eq!(binary.lines, lines("new file: a.bin\nBinary file differs"));
        let empty = untracked_diff("e", b"", false);
        assert_eq!(empty.lines, lines("new file: e\nEmpty file"));
        let cut = untracked_diff("big", b"one\ntw", true);
        assert_eq!(cut.lines[1], "@@ -0,0 +1,1 @@");
        assert_eq!(cut.lines.last().map(String::as_str), Some(CUT_NOTE));
    }

    #[test]
    fn f2_and_f8_pick_the_command_for_each_kind_of_row() {
        let mut status = parse_status(STATUS);
        // Added with `git add -N`: a work-tree A.
        status.changes.insert(
            "ita.rs".into(),
            crate::git::Change {
                kind: Kind::Added,
                index: '.',
                worktree: 'A',
                orig_path: None,
                index_oid: String::new(),
            },
        );
        let rows = change_rows(&status);
        let row = |group: Group, path: &str| {
            rows.iter()
                .find(|row| row.group == group && row.path == path)
                .unwrap()
        };
        let cmds = |row: &ChangeRow, action| {
            action_commands(row, action)
                .iter()
                .map(|args| args.join(" "))
                .collect::<Vec<_>>()
        };
        let one = |text: &str| vec![text.to_string()];

        // F2: staged rows out of the index, the rest into it.
        let staged = row(Group::Staged, "staged.rs");
        assert_eq!(stage_action(staged), RowAction::Unstage);
        assert_eq!(
            cmds(staged, RowAction::Unstage),
            one("restore --staged -- staged.rs")
        );
        let added = row(Group::Staged, "added.rs");
        assert_eq!(
            cmds(added, RowAction::Unstage),
            one("rm --cached -f -q -- added.rs"),
            "works with no commit yet too"
        );
        assert_eq!(RowAction::Unstage.lands_in(added), Some(Group::Untracked));
        assert_eq!(RowAction::Unstage.lands_in(staged), Some(Group::Changes));
        let renamed = row(Group::Staged, "src/new.rs");
        assert_eq!(
            cmds(renamed, RowAction::Unstage),
            one("restore --staged -- src/new.rs src/old.rs")
        );
        for (group, path) in [
            (Group::Changes, "gone.rs"),
            (Group::Changes, "fight.rs"),
            (Group::Untracked, "notes.txt"),
        ] {
            let row = row(group, path);
            assert_eq!(stage_action(row), RowAction::Stage, "{path}");
            assert_eq!(cmds(row, RowAction::Stage), one(&format!("add -- {path}")));
            assert_eq!(RowAction::Stage.lands_in(row), Some(Group::Staged));
        }
        assert_eq!(
            cmds(row(Group::Untracked, "newdir/"), RowAction::Stage),
            one("add -- newdir")
        );

        // F8: work-tree changes back as staged; refused where that's wrong.
        for path in ["src/unstaged.rs", "gone.rs", "both.rs"] {
            let row = row(Group::Changes, path);
            assert_eq!(discard_action(row), Ok(RowAction::Discard), "{path}");
            assert_eq!(
                cmds(row, RowAction::Discard),
                one(&format!("restore --worktree -- {path}"))
            );
        }
        for path in ["fight.rs", "ita.rs"] {
            let note = discard_action(row(Group::Changes, path)).unwrap_err();
            assert!(note.contains(path), "{note}");
        }
        // Staged: everything back to HEAD, but what HEAD doesn't have goes
        // to the trash first rather than being deleted by git.
        for path in ["staged.rs", "both.rs", "removed.rs"] {
            let row = row(Group::Staged, path);
            assert_eq!(discard_action(row), Ok(RowAction::DiscardStaged), "{path}");
            assert_eq!(
                cmds(row, RowAction::DiscardStaged),
                one(&format!(
                    "restore --staged --worktree --source=HEAD -- {path}"
                ))
            );
        }
        assert_eq!(discard_action(added), Ok(RowAction::DropNew));
        assert_eq!(
            cmds(added, RowAction::DropNew),
            one("rm --cached -f -q -- added.rs")
        );
        assert_eq!(discard_action(renamed), Ok(RowAction::DropNew));
        assert_eq!(
            cmds(renamed, RowAction::DropNew),
            vec![
                "rm --cached -f -q -- src/new.rs".to_string(),
                "restore --staged --worktree --source=HEAD -- src/old.rs".to_string(),
            ]
        );
        let untracked = row(Group::Untracked, "newdir/");
        assert_eq!(discard_action(untracked), Ok(RowAction::DeleteUntracked));
        assert!(cmds(untracked, RowAction::DeleteUntracked).is_empty());
        assert!(RowAction::DropNew.deletes_file() && !RowAction::Discard.deletes_file());

        // The F-key bar's words.
        let labels: Vec<_> = [
            RowAction::Stage,
            RowAction::Unstage,
            RowAction::Discard,
            RowAction::DiscardStaged,
            RowAction::DropNew,
            RowAction::DeleteUntracked,
        ]
        .map(RowAction::label)
        .to_vec();
        assert_eq!(
            labels,
            ["Stage", "Unstage", "Discard", "Discard", "Delete", "Delete"]
        );
    }

    #[test]
    fn reading_is_capped() {
        let (bytes, cut) = read_capped(&b"abcdef"[..], 4).unwrap();
        assert_eq!((bytes.as_slice(), cut), (&b"abcd"[..], true));
        let (bytes, cut) = read_capped(&b"abcd"[..], 4).unwrap();
        assert_eq!((bytes.as_slice(), cut), (&b"abcd"[..], false));
    }

    #[test]
    fn the_file_of_a_request_uses_the_repos_slashes() {
        let request = DiffRequest {
            root: PathBuf::from("/r"),
            kind: DiffKind::Untracked,
            path: "newdir/".into(),
            commit: None,
            orig_path: None,
        };
        assert_eq!(request.file(), Path::new("/r").join("newdir"));
    }

    #[test]
    fn conflict_markers_are_lines_that_start_or_end_a_conflict() {
        assert!(has_marker_line(b"a\n<<<<<<< HEAD\nb\n"));
        assert!(has_marker_line(b"a\n>>>>>>> other"));
        assert!(!has_marker_line(b"a\n=======\nb\n"));
        assert!(!has_marker_line(b"text <<<<<<< inside\n"));
        let dir = std::env::temp_dir().join("pc_test_conflict_markers");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("c.txt"), "<<<<<<< HEAD\nx\n").unwrap();
        assert!(has_conflict_markers(&dir.join("c.txt")));
        assert!(!has_conflict_markers(&dir.join("missing.txt")));
        assert!(!has_conflict_markers(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_commits_files_come_with_their_letters_renames_and_copies() {
        let output = "M\0src/a b.rs\0R087\0old name.txt\0nowa nazwa ż.txt\0\
A\0dir/added.rs\0D\0gone.rs\0C100\0orig.rs\0copy.rs\0T\0link\0";
        let files: Vec<(char, Kind, String, Option<String>)> = parse_name_status(output.as_bytes())
            .into_iter()
            .map(|file| (file.letter, file.kind, file.path, file.orig_path))
            .collect();
        let file = |letter, kind, path: &str, orig: Option<&str>| {
            (letter, kind, path.to_string(), orig.map(String::from))
        };
        assert_eq!(
            files,
            [
                file('M', Kind::Modified, "src/a b.rs", None),
                file('R', Kind::Renamed, "nowa nazwa ż.txt", Some("old name.txt")),
                file('A', Kind::Added, "dir/added.rs", None),
                file('D', Kind::Deleted, "gone.rs", None),
                file('C', Kind::Added, "copy.rs", Some("orig.rs")),
                file('M', Kind::Modified, "link", None),
            ]
        );
        assert!(parse_name_status(b"").is_empty());
        // Cut short: what's whole is kept.
        assert_eq!(parse_name_status(b"M\0a.rs\0R100\0old").len(), 1);
    }

    #[test]
    fn a_commits_diff_is_against_its_first_parent_or_nothing() {
        let commit = |parent: Option<&str>| Commit {
            hash: "c1".into(),
            short: "c1".into(),
            parent: parent.map(String::from),
            subject: "s".into(),
        };
        let args = |parent, orig| commit_diff_args(&commit(parent), "a b.rs", orig).join(" ");
        let start =
            "-c core.quotePath=false diff-tree -p -M --no-commit-id --no-color --no-ext-diff";
        assert_eq!(args(Some("p1"), None), format!("{start} p1 c1 -- a b.rs"));
        assert_eq!(
            args(Some("p1"), Some("old.rs")),
            format!("{start} p1 c1 -- old.rs a b.rs")
        );
        assert_eq!(args(None, None), format!("{start} --root c1 -- a b.rs"));
    }

    #[test]
    fn a_real_commits_files_and_diffs_root_rename_and_merge() {
        use crate::git::test_repo::*;
        if !has_git() {
            return;
        }
        let name = "pc_git_diff_commit";
        let work = with_origin(name, &[("old name.txt", "one\ntwo\nthree\n")]);
        let commit_of = |hash: &str| {
            let parents = git(&work, &["rev-list", "--parents", "-n", "1", hash]);
            Commit {
                hash: hash.to_string(),
                short: hash[..7].to_string(),
                parent: parents.split(' ').nth(1).map(String::from),
                subject: String::new(),
            }
        };
        // The root commit: everything added.
        let root = git(&work, &["rev-parse", "HEAD"]);
        let files = commit_files(&work, &commit_of(&root)).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            (files[0].letter, files[0].path.as_str()),
            ('A', "old name.txt")
        );

        // A rename to a unicode name with spaces, and a new file in a
        // directory.
        std::fs::rename(work.join("old name.txt"), work.join("nowa ż.txt")).unwrap();
        std::fs::create_dir_all(work.join("dir")).unwrap();
        std::fs::write(work.join("dir/new.rs"), "fn main() {}\n").unwrap();
        let renamed = commit_of(&commit_all(&work, "rename"));
        let files = commit_files(&work, &renamed).unwrap();
        let listed: Vec<(char, &str, Option<&str>)> = files
            .iter()
            .map(|f| (f.letter, f.path.as_str(), f.orig_path.as_deref()))
            .collect();
        assert_eq!(
            listed,
            [
                ('A', "dir/new.rs", None),
                ('R', "nowa ż.txt", Some("old name.txt"))
            ]
        );
        let request = DiffRequest {
            root: work.clone(),
            kind: DiffKind::Commit,
            path: "dir/new.rs".into(),
            orig_path: None,
            commit: Some(renamed.clone()),
        };
        let diff = run(&request).unwrap();
        assert!(
            diff.lines.iter().any(|l| l == "+fn main() {}"),
            "{:?}",
            diff.lines
        );
        assert!(
            !diff.lines.iter().any(|l| l.starts_with(&renamed.hash)),
            "no commit id"
        );
        let request = DiffRequest {
            path: "nowa ż.txt".into(),
            orig_path: Some("old name.txt".into()),
            ..request
        };
        let diff = run(&request).unwrap();
        assert!(
            diff.lines.iter().any(|l| l == "rename to nowa ż.txt"),
            "{:?}",
            diff.lines
        );

        // A merge: its files are what it brought against its first parent.
        let main = git(&work, &["symbolic-ref", "--short", "HEAD"]);
        git(&work, &["checkout", "-q", "-b", "side"]);
        std::fs::write(work.join("side.txt"), "side\n").unwrap();
        commit_all(&work, "side");
        git(&work, &["checkout", "-q", &main]);
        std::fs::write(work.join("main.txt"), "main\n").unwrap();
        commit_all(&work, "main");
        git(
            &work,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "merge",
                "-q",
                "--no-edit",
                "--no-ff",
                "side",
            ],
        );
        let merge = commit_of(&git(&work, &["rev-parse", "HEAD"]));
        let files = commit_files(&work, &merge).unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["side.txt"]);
        remove(name);
    }
}
