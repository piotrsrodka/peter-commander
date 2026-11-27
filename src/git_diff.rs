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

use crate::git::{Kind, RepoStatus};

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
/// of: it's read from the disk instead.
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
        DiffKind::Untracked => return None,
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
            orig_path: None,
        };
        assert_eq!(request.file(), Path::new("/r").join("newdir"));
    }
}
