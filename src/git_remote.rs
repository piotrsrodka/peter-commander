//! Command > Git Fetch, Pull, Commit and Push, for the active pane's
//! repository: a look at its branch first (`look`), what that means
//! (`next`: a question to confirm, the commit message to ask for, or just
//! a note; a fetch goes straight ahead), then git itself (`run`) — each on
//! a worker thread, never on the UI thread (see `App::poll_git_op`).
//!
//! Only the user starts any of them: pc never fetches on its own.
//!
//! Git never gets to ask anything: no terminal prompt, no askpass program,
//! ssh in batch mode, stdin from nowhere. A push or pull needing a password
//! git can't find (a credential helper, an ssh agent) fails with git's own
//! message instead of waiting on the terminal under the panes.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Fetch,
    Pull,
    Commit,
    Push,
}

impl Op {
    /// The dialog's and the error's title.
    pub fn title(self) -> &'static str {
        match self {
            Op::Fetch => "Git Fetch",
            Op::Pull => "Git Pull",
            Op::Commit => "Git Commit",
            Op::Push => "Git Push",
        }
    }

    /// The menu bar's readout while it runs.
    pub fn busy(self) -> &'static str {
        match self {
            Op::Fetch => "Fetch\u{2026}",
            Op::Pull => "Pull\u{2026}",
            Op::Commit => "Commit\u{2026}",
            Op::Push => "Push\u{2026}",
        }
    }
}

/// Where the repository's branch stands, as far as pushing and pulling go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Branch {
    NotARepo,
    /// Detached HEAD: no branch to push or pull.
    Detached,
    NoUpstream {
        branch: String,
        /// There's a remote named origin to push it to.
        has_origin: bool,
    },
    Tracking {
        branch: String,
        /// As git names it: `origin/master`.
        upstream: String,
        /// Commits the upstream doesn't have, as of the last fetch or
        /// push; `None` when git can't tell (its remote-tracking ref is
        /// gone).
        ahead: Option<u32>,
    },
}

/// What a confirmed push, pull or commit runs (or a fetch, unasked), and
/// what the dialog asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub op: Op,
    /// The directory git runs in: the pane's.
    pub dir: PathBuf,
    /// Git's arguments.
    pub args: Vec<String>,
    /// The dialog's lines.
    pub question: Vec<String>,
    /// The confirming button.
    pub button: &'static str,
    /// The flash once a push went through (a pull's says where it went);
    /// a fetch's remote; a commit's message.
    pub pushed: String,
}

/// Git Commit, looked at: what the dialog says before asking for the
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitPrep {
    pub dir: PathBuf,
    /// Files in the index that differ from HEAD.
    pub staged: u32,
    /// `None` on a detached HEAD.
    pub branch: Option<String>,
}

impl CommitPrep {
    /// The dialog's line: `Commit 3 staged files on master`.
    pub fn question(&self) -> String {
        let files = if self.staged == 1 {
            "1 staged file".to_string()
        } else {
            format!("{} staged files", self.staged)
        };
        match &self.branch {
            Some(branch) => format!("Commit {files} on {branch}"),
            None => format!("Commit {files} (detached HEAD)"),
        }
    }

    /// `git commit -m <message>`, as typed (no shell between).
    pub fn request(&self, message: &str) -> Request {
        Request {
            op: Op::Commit,
            dir: self.dir.clone(),
            args: vec!["commit".to_string(), "-m".to_string(), message.to_string()],
            question: Vec::new(),
            button: "Commit",
            pushed: message.to_string(),
        }
    }
}

/// What Git Push or Git Pull does after looking at the branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// The confirmation dialog.
    Ask(Request),
    /// Git Commit's dialog, for the message.
    Commit(CommitPrep),
    /// Run with nothing asked (a fetch changes nothing local but the
    /// remote-tracking branches).
    Run(Request),
    /// Nothing to do, said in passing ("Nothing to push").
    Flash(String),
    /// Nothing that can be done, and why.
    Notice(String),
}

/// How git went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub success: bool,
    /// Git's stdout and stderr, in that order.
    pub stdout: String,
    pub stderr: String,
    /// HEAD before and after (a pull that moved it fast-forwarded).
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    /// HEAD after, abbreviated as git abbreviates it here.
    pub short_after: Option<String>,
    /// After a fetch: the branch's upstream (`origin/master`) and how many
    /// commits it has that HEAD doesn't; `None` without an upstream.
    pub behind: Option<(String, Option<u32>)>,
}

/// Git in `dir`, never asking for anything: no terminal prompt (git opens
/// `/dev/tty` itself otherwise), no askpass program, stdin from nowhere.
fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env_remove("SSH_ASKPASS_REQUIRE")
        // No advice blocks (git 2.45 and later): only what went wrong.
        .env("GIT_ADVICE", "0")
        // No editor for a commit message either (`-m` gives it anyway).
        .env("GIT_EDITOR", "true")
        .stdin(Stdio::null());
    command
}

/// Git's output for `args` in `dir`, trimmed, if it worked. Only for
/// asking (no locks taken, see `git::run_git`).
fn ask(dir: &Path, args: &[&str]) -> Option<String> {
    let output = git_command(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Where the branch of the repo at `dir` stands: a few quick local git
/// commands, nothing fetched.
pub fn look(dir: &Path) -> Branch {
    if ask(dir, &["rev-parse", "--is-inside-work-tree"]).as_deref() != Some("true") {
        return Branch::NotARepo;
    }
    let Some(branch) = ask(dir, &["symbolic-ref", "-q", "--short", "HEAD"]) else {
        return Branch::Detached;
    };
    let upstream = ask(
        dir,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )
    .filter(|upstream| !upstream.is_empty());
    match upstream {
        Some(upstream) => {
            let ahead = ask(dir, &["rev-list", "--count", "@{upstream}..HEAD", "--"])
                .and_then(|count| count.parse().ok());
            Branch::Tracking {
                branch,
                upstream,
                ahead,
            }
        }
        None => {
            let has_origin = ask(dir, &["remote"])
                .is_some_and(|remotes| remotes.lines().any(|remote| remote == "origin"));
            Branch::NoUpstream { branch, has_origin }
        }
    }
}

fn commits(n: u32) -> String {
    if n == 1 {
        "1 commit".to_string()
    } else {
        format!("{n} commits")
    }
}

/// What `op` does in `dir`, where the branch stands as `branch` says.
pub fn next(op: Op, dir: &Path, branch: Branch) -> Next {
    let ask = |args: &[&str], question: Vec<String>, button, pushed: String| {
        Next::Ask(Request {
            op,
            dir: dir.to_path_buf(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            question,
            button,
            pushed,
        })
    };
    let verb = match op {
        Op::Push => "push",
        Op::Pull => "pull",
        // Neither is asked about here: `prepare` sees to them.
        Op::Fetch => "fetch",
        Op::Commit => "commit",
    };
    match (op, branch) {
        (_, Branch::NotARepo) => Next::Notice("Not a git repository".to_string()),
        (_, Branch::Detached) => Next::Notice(format!(
            "Not on a branch (detached HEAD): nothing to {verb}"
        )),
        (
            Op::Push,
            Branch::NoUpstream {
                branch,
                has_origin: true,
            },
        ) => ask(
            &["push", "-u", "origin", &branch],
            vec![
                format!("{branch} has no upstream yet."),
                format!("Push it and set upstream origin/{branch}?"),
            ],
            "Push",
            format!("Pushed {branch} to origin/{branch}, upstream set"),
        ),
        (Op::Push, Branch::NoUpstream { branch, .. }) => Next::Notice(format!(
            "{branch} has no upstream and there's no origin remote: nowhere to push to"
        )),
        (Op::Pull, Branch::NoUpstream { branch, .. }) => {
            Next::Notice(format!("{branch} has no upstream: nowhere to pull from"))
        }
        (Op::Push, Branch::Tracking { ahead: Some(0), .. }) => {
            Next::Flash("Nothing to push".to_string())
        }
        (
            Op::Push,
            Branch::Tracking {
                upstream,
                ahead: Some(n),
                ..
            },
        ) => ask(
            &["push"],
            vec![format!("Push {} to {upstream}?", commits(n))],
            "Push",
            format!("Pushed {} to {upstream}", commits(n)),
        ),
        (
            Op::Push,
            Branch::Tracking {
                branch,
                upstream,
                ahead: None,
            },
        ) => ask(
            &["push"],
            vec![format!("Push {branch} to {upstream}?")],
            "Push",
            format!("Pushed {branch} to {upstream}"),
        ),
        // `--no-rebase`: a `pull.rebase` setting can't make it a rebase.
        (Op::Pull, Branch::Tracking { upstream, .. }) => ask(
            &["pull", "--ff-only", "--no-rebase"],
            vec![format!("Pull {upstream} (fast-forward only)?")],
            "Pull",
            String::new(),
        ),
        (Op::Fetch | Op::Commit, _) => Next::Notice(format!("Nothing to {verb} here")),
    }
}

/// The remote a fetch is from: the branch's upstream's, else `origin`,
/// else the only (first) one there is. `None` with no remote at all.
fn fetch_remote(dir: &Path) -> Option<String> {
    let upstream_remote = ask(dir, &["symbolic-ref", "-q", "--short", "HEAD"])
        .and_then(|branch| {
            ask(
                dir,
                &["config", "--get", &format!("branch.{branch}.remote")],
            )
        })
        .filter(|remote| !remote.is_empty());
    if upstream_remote.is_some() {
        return upstream_remote;
    }
    let remotes = ask(dir, &["remote"])?;
    let remotes: Vec<&str> = remotes.lines().filter(|line| !line.is_empty()).collect();
    if remotes.contains(&"origin") {
        return Some("origin".to_string());
    }
    remotes.first().map(|remote| remote.to_string())
}

/// Git Fetch: straight ahead, from the remote `fetch_remote` picks.
fn prepare_fetch(dir: &Path) -> Next {
    if ask(dir, &["rev-parse", "--is-inside-work-tree"]).as_deref() != Some("true") {
        return Next::Notice("Not a git repository".to_string());
    }
    let Some(remote) = fetch_remote(dir) else {
        return Next::Notice("No remote to fetch from".to_string());
    };
    Next::Run(Request {
        op: Op::Fetch,
        dir: dir.to_path_buf(),
        args: vec!["fetch".to_string(), remote.clone()],
        question: Vec::new(),
        button: "",
        pushed: remote,
    })
}

/// Git Commit: how many files are staged, freshly asked; none, a note.
fn prepare_commit(dir: &Path) -> Next {
    if ask(dir, &["rev-parse", "--is-inside-work-tree"]).as_deref() != Some("true") {
        return Next::Notice("Not a git repository".to_string());
    }
    // Against HEAD, or (no commit yet) the empty tree.
    let Some(names) = ask(dir, &["diff", "--cached", "--name-only", "-z"]) else {
        return Next::Notice("Git Commit: cannot read what's staged".to_string());
    };
    let staged = names.split('\0').filter(|name| !name.is_empty()).count() as u32;
    if staged == 0 {
        return Next::Notice(
            "Nothing staged to commit (F2 in Git Changes stages a file)".to_string(),
        );
    }
    Next::Commit(CommitPrep {
        dir: dir.to_path_buf(),
        staged,
        branch: ask(dir, &["symbolic-ref", "-q", "--short", "HEAD"]),
    })
}

/// What `op` does in `dir`, looked at on the worker thread.
pub fn prepare(op: Op, dir: &Path) -> Next {
    match op {
        Op::Fetch => prepare_fetch(dir),
        Op::Commit => prepare_commit(dir),
        Op::Push | Op::Pull => next(op, dir, look(dir)),
    }
}

/// The ssh git is to run, in batch mode (no passphrase or host-key
/// question on the terminal): `None` to leave it as it is — the user set
/// one up in the environment, or a `core.sshCommand` that isn't ssh
/// itself (a wrapper may not take `-o`).
fn batch_ssh(dir: &Path) -> Option<String> {
    if std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some() {
        return None;
    }
    match ask(dir, &["config", "--get", "core.sshCommand"]) {
        None => Some("ssh -o BatchMode=yes".to_string()),
        Some(own) => {
            let program = own.split_whitespace().next().unwrap_or("");
            let name = Path::new(program)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned());
            (name.as_deref() == Some("ssh")).then(|| format!("{own} -o BatchMode=yes"))
        }
    }
}

/// Runs what `request` asks for, on the worker thread.
pub fn run(request: &Request) -> std::io::Result<Outcome> {
    let dir = &request.dir;
    let head = || ask(dir, &["rev-parse", "HEAD"]);
    let head_before = head();
    let mut command = git_command(dir);
    command.args(&request.args);
    if let Some(ssh) = batch_ssh(dir) {
        command.env("GIT_SSH_COMMAND", ssh);
    }
    let output = command.output()?;
    let behind = (request.op == Op::Fetch)
        .then(|| {
            ask(
                dir,
                &[
                    "rev-parse",
                    "--abbrev-ref",
                    "--symbolic-full-name",
                    "@{upstream}",
                ],
            )
        })
        .flatten()
        .filter(|upstream| !upstream.is_empty())
        .map(|upstream| {
            let count = ask(dir, &["rev-list", "--count", "HEAD..@{upstream}", "--"])
                .and_then(|count| count.parse().ok());
            (upstream, count)
        });
    Ok(Outcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        head_before,
        head_after: head(),
        short_after: ask(dir, &["rev-parse", "--short", "HEAD"]),
        behind,
    })
}

/// The longest part of a commit message the flash repeats.
const SHORT_SUBJECT: usize = 40;

/// A commit message's first line, cut to `SHORT_SUBJECT` (`…` after).
fn short_subject(message: &str) -> String {
    let first = message.lines().next().unwrap_or("").trim();
    if first.chars().count() <= SHORT_SUBJECT {
        return first.to_string();
    }
    let cut: String = first.chars().take(SHORT_SUBJECT).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// The longest git message the error box shows; Show Logs has it all.
const SHORT_ERROR: usize = 300;

/// Git's message for the error box: its stderr (stdout when that's
/// empty) without the `hint:` lines, on one line. A long one keeps its
/// end, where git says why (in whatever language it speaks), and loses
/// its start (`…` there).
pub fn short_error(outcome: &Outcome) -> String {
    let text = if outcome.stderr.trim().is_empty() {
        &outcome.stdout
    } else {
        &outcome.stderr
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("hint:"))
        .collect();
    let joined = lines.join(" ");
    if joined.is_empty() {
        return "git gave no message".to_string();
    }
    let count = joined.chars().count();
    if count <= SHORT_ERROR {
        return joined;
    }
    let tail: String = joined.chars().skip(count - SHORT_ERROR).collect();
    format!("\u{2026}{}", tail.trim_start())
}

/// How it went: the flash for success, the error box's text for failure.
pub fn result(request: &Request, outcome: &Outcome) -> Result<String, String> {
    if !outcome.success {
        return Err(format!(
            "{} failed: {} (all of git's output in Show Logs, Ctrl+L)",
            request.op.title(),
            short_error(outcome)
        ));
    }
    Ok(match request.op {
        Op::Push => request.pushed.clone(),
        Op::Pull if outcome.head_before == outcome.head_after => "Already up to date".to_string(),
        Op::Pull => format!(
            "Pulled: fast-forward to {}",
            outcome.short_after.as_deref().unwrap_or("?")
        ),
        Op::Fetch => match &outcome.behind {
            Some((_, Some(0))) => "Fetched: up to date".to_string(),
            Some((upstream, Some(n))) => format!("Fetched: {upstream} is {} ahead", commits(*n)),
            // No upstream (or its remote-tracking ref is gone): just where
            // it came from.
            _ => format!("Fetched {}", request.pushed),
        },
        Op::Commit => format!(
            "Committed {}: {}",
            outcome.short_after.as_deref().unwrap_or("?"),
            short_subject(&request.pushed)
        ),
    })
}

/// The log's account of it: the command, and everything git said.
pub fn log_lines(request: &Request, outcome: &Outcome) -> Vec<String> {
    let mut lines = vec![format!(
        "{} in {}: git {} ({})",
        request.op.title(),
        request.dir.display(),
        request.args.join(" "),
        if outcome.success { "done" } else { "failed" }
    )];
    lines.extend(
        outcome
            .stdout
            .lines()
            .chain(outcome.stderr.lines())
            .filter(|line| !line.trim().is_empty())
            .map(|line| format!("  {line}")),
    );
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::test_repo::*;

    fn branch_of(work: &Path) -> String {
        git(work, &["symbolic-ref", "--short", "HEAD"])
    }

    fn ask_of(next: Next) -> Request {
        match next {
            Next::Ask(request) => request,
            other => panic!("no question: {other:?}"),
        }
    }

    /// The test's own commit in `work`, adding `file`.
    fn add_commit(work: &Path, file: &str) -> String {
        std::fs::write(work.join(file), format!("{file}\n")).unwrap();
        commit_all(work, &format!("Add {file}"))
    }

    #[test]
    fn push_sends_the_commits_ahead_and_none_are_left() {
        if !has_git() {
            return;
        }
        let name = "pc_git_remote_push";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        push(&work);
        let branch = branch_of(&work);
        let upstream = format!("origin/{branch}");
        assert_eq!(
            prepare(Op::Push, &work),
            Next::Flash("Nothing to push".to_string())
        );
        add_commit(&work, "b.txt");
        add_commit(&work, "c.txt");
        add_commit(&work, "d.txt");
        let request = ask_of(prepare(Op::Push, &work));
        assert_eq!(request.question, [format!("Push 3 commits to {upstream}?")]);
        assert_eq!(request.button, "Push");
        let outcome = run(&request).unwrap();
        assert!(outcome.success, "{outcome:?}");
        assert_eq!(
            result(&request, &outcome),
            Ok(format!("Pushed 3 commits to {upstream}"))
        );
        assert!(matches!(
            look(&work),
            Branch::Tracking { ahead: Some(0), .. }
        ));
        let origin = work.parent().unwrap().join("origin.git");
        assert_eq!(
            git(&origin, &["rev-parse", &branch]),
            git(&work, &["rev-parse", "HEAD"])
        );
        // One commit, said as one.
        add_commit(&work, "e.txt");
        let request = ask_of(prepare(Op::Push, &work));
        assert_eq!(request.question, [format!("Push 1 commit to {upstream}?")]);
        remove(name);
    }

    #[test]
    fn push_without_an_upstream_sets_it_on_origin() {
        if !has_git() {
            return;
        }
        let name = "pc_git_remote_no_upstream";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        let branch = branch_of(&work);
        assert_eq!(
            look(&work),
            Branch::NoUpstream {
                branch: branch.clone(),
                has_origin: true
            }
        );
        let request = ask_of(prepare(Op::Push, &work));
        assert_eq!(
            request.question,
            [
                format!("{branch} has no upstream yet."),
                format!("Push it and set upstream origin/{branch}?"),
            ]
        );
        assert_eq!(request.args, ["push", "-u", "origin", branch.as_str()]);
        // Nowhere to pull from yet.
        assert_eq!(
            prepare(Op::Pull, &work),
            Next::Notice(format!("{branch} has no upstream: nowhere to pull from"))
        );
        let outcome = run(&request).unwrap();
        assert!(outcome.success, "{outcome:?}");
        assert_eq!(
            result(&request, &outcome),
            Ok(format!("Pushed {branch} to origin/{branch}, upstream set"))
        );
        assert_eq!(
            look(&work),
            Branch::Tracking {
                branch: branch.clone(),
                upstream: format!("origin/{branch}"),
                ahead: Some(0)
            }
        );
        // No origin at all: nowhere to push to.
        git(&work, &["remote", "rename", "origin", "elsewhere"]);
        git(&work, &["branch", "--unset-upstream"]);
        assert_eq!(
            prepare(Op::Push, &work),
            Next::Notice(format!(
                "{branch} has no upstream and there's no origin remote: nowhere to push to"
            ))
        );
        remove(name);
    }

    #[test]
    fn pull_fast_forwards_and_then_is_up_to_date() {
        if !has_git() {
            return;
        }
        let name = "pc_git_remote_pull";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        push(&work);
        let other = clone_origin(name, "other");
        let theirs = add_commit(&other, "b.txt");
        git(&other, &["push", "-q"]);
        let upstream = format!("origin/{}", branch_of(&work));
        let request = ask_of(prepare(Op::Pull, &work));
        assert_eq!(
            request.question,
            [format!("Pull {upstream} (fast-forward only)?")]
        );
        let outcome = run(&request).unwrap();
        assert!(outcome.success, "{outcome:?}");
        assert_eq!(git(&work, &["rev-parse", "HEAD"]), theirs);
        let short = git(&work, &["rev-parse", "--short", "HEAD"]);
        assert_eq!(
            result(&request, &outcome),
            Ok(format!("Pulled: fast-forward to {short}"))
        );
        assert!(work.join("b.txt").is_file());
        let outcome = run(&request).unwrap();
        assert_eq!(
            result(&request, &outcome),
            Ok("Already up to date".to_string())
        );
        remove(name);
    }

    #[test]
    fn a_diverged_pull_fails_and_leaves_head_be() {
        if !has_git() {
            return;
        }
        let name = "pc_git_remote_diverged";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        push(&work);
        // Even set to rebase, it stays fast-forward only.
        git(&work, &["config", "pull.rebase", "true"]);
        let other = clone_origin(name, "other");
        add_commit(&other, "theirs.txt");
        git(&other, &["push", "-q"]);
        let ours = add_commit(&work, "ours.txt");
        let request = ask_of(prepare(Op::Pull, &work));
        let outcome = run(&request).unwrap();
        assert!(!outcome.success, "{outcome:?}");
        assert_eq!(git(&work, &["rev-parse", "HEAD"]), ours);
        let error = result(&request, &outcome).unwrap_err();
        assert!(error.starts_with("Git Pull failed: "), "{error}");
        assert!(!error.contains("hint:"), "{error}");
        assert!(
            log_lines(&request, &outcome)[0].ends_with("(failed)"),
            "{:?}",
            log_lines(&request, &outcome)
        );
        remove(name);
    }

    #[test]
    fn outside_a_repo_or_on_a_detached_head_theres_nothing_to_do() {
        if !has_git() {
            return;
        }
        let name = "pc_git_remote_detached";
        let base = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        assert_eq!(look(&base), Branch::NotARepo);
        let work = with_origin(name, &[("a.txt", "a\n")]);
        git(&work, &["checkout", "-q", "--detach"]);
        assert_eq!(look(&work), Branch::Detached);
        assert_eq!(
            prepare(Op::Pull, &work),
            Next::Notice("Not on a branch (detached HEAD): nothing to pull".to_string())
        );
        remove(name);
    }

    fn run_of(next: Next) -> Request {
        match next {
            Next::Run(request) => request,
            other => panic!("not run straight away: {other:?}"),
        }
    }

    #[test]
    fn fetch_counts_what_the_upstream_has_new_and_changes_nothing_local() {
        if !has_git() {
            return;
        }
        let name = "pc_git_remote_fetch";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        // No upstream yet: from origin, said as such.
        let request = run_of(prepare(Op::Fetch, &work));
        assert_eq!(request.args, ["fetch", "origin"]);
        let outcome = run(&request).unwrap();
        assert!(outcome.success, "{outcome:?}");
        assert_eq!(result(&request, &outcome), Ok("Fetched origin".to_string()));

        push(&work);
        let upstream = format!("origin/{}", branch_of(&work));
        let outcome = run(&request).unwrap();
        assert_eq!(
            result(&request, &outcome),
            Ok("Fetched: up to date".to_string())
        );

        let other = clone_origin(name, "other");
        for file in ["b.txt", "c.txt", "d.txt"] {
            add_commit(&other, file);
        }
        git(&other, &["push", "-q"]);
        let head = git(&work, &["rev-parse", "HEAD"]);
        let request = run_of(prepare(Op::Fetch, &work));
        let outcome = run(&request).unwrap();
        assert!(outcome.success, "{outcome:?}");
        assert_eq!(
            result(&request, &outcome),
            Ok(format!("Fetched: {upstream} is 3 commits ahead"))
        );
        assert_eq!(git(&work, &["rev-parse", "HEAD"]), head, "HEAD stays");
        assert!(!work.join("b.txt").exists(), "the work tree stays");
        assert_eq!(
            git(&work, &["rev-list", "--count", "HEAD..@{upstream}"]),
            "3"
        );
        remove(name);
    }

    #[test]
    fn fetch_without_a_remote_says_so_and_from_a_lost_one_fails_with_git_s_words() {
        if !has_git() {
            return;
        }
        let name = "pc_git_remote_fetch_no_remote";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        git(&work, &["remote", "remove", "origin"]);
        assert_eq!(
            prepare(Op::Fetch, &work),
            Next::Notice("No remote to fetch from".to_string())
        );
        // A remote that isn't there any more: git's refusal.
        let gone = work.parent().unwrap().join("gone.git");
        git(
            &work,
            &["remote", "add", "elsewhere", &gone.to_string_lossy()],
        );
        let request = run_of(prepare(Op::Fetch, &work));
        assert_eq!(request.args, ["fetch", "elsewhere"]);
        let outcome = run(&request).unwrap();
        assert!(!outcome.success, "{outcome:?}");
        let error = result(&request, &outcome).unwrap_err();
        assert!(error.starts_with("Git Fetch failed: "), "{error}");
        assert!(log_lines(&request, &outcome)[0].ends_with("git fetch elsewhere (failed)"));
        // Outside a repo: nothing to fetch.
        let plain = work.parent().unwrap().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(
            prepare(Op::Fetch, &plain),
            Next::Notice("Not a git repository".to_string())
        );
        remove(name);
    }

    /// `work` committing as the test's user, whoever runs the tests.
    fn commit_as_test_user(work: &Path) {
        git(work, &["config", "user.name", "Test"]);
        git(work, &["config", "user.email", "test@example.com"]);
        git(work, &["config", "commit.gpgsign", "false"]);
        // Its own hooks, whatever `core.hooksPath` the user has.
        let hooks = work.join(".git/hooks");
        git(
            work,
            &["config", "core.hooksPath", &hooks.to_string_lossy()],
        );
    }

    #[test]
    fn commit_counts_the_staged_files_and_commits_them_with_the_message() {
        if !has_git() {
            return;
        }
        let name = "pc_git_remote_commit";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        commit_as_test_user(&work);
        let branch = branch_of(&work);
        // Changed but not staged: nothing to commit.
        std::fs::write(work.join("a.txt"), "changed\n").unwrap();
        std::fs::write(work.join("b.txt"), "b\n").unwrap();
        assert_eq!(
            prepare(Op::Commit, &work),
            Next::Notice("Nothing staged to commit (F2 in Git Changes stages a file)".to_string())
        );
        git(&work, &["add", "a.txt", "b.txt"]);
        let Next::Commit(prep) = prepare(Op::Commit, &work) else {
            panic!("no dialog");
        };
        assert_eq!(prep.staged, 2);
        assert_eq!(
            prep.question(),
            format!("Commit 2 staged files on {branch}")
        );
        let message = "Change a and add b, with a message longer than forty characters";
        let request = prep.request(message);
        assert_eq!(request.args, ["commit", "-m", message]);
        let outcome = run(&request).unwrap();
        assert!(outcome.success, "{outcome:?}");
        let short = git(&work, &["rev-parse", "--short", "HEAD"]);
        assert_eq!(
            result(&request, &outcome),
            Ok(format!(
                "Committed {short}: Change a and add b, with a message longe\u{2026}"
            ))
        );
        assert_eq!(git(&work, &["log", "-1", "--format=%B"]), message);
        assert_eq!(git(&work, &["status", "--porcelain"]), "");
        // One file, said as one; on a detached HEAD, said so.
        git(&work, &["checkout", "-q", "--detach"]);
        std::fs::write(work.join("c.txt"), "c\n").unwrap();
        git(&work, &["add", "c.txt"]);
        let Next::Commit(prep) = prepare(Op::Commit, &work) else {
            panic!("no dialog");
        };
        assert_eq!(prep.question(), "Commit 1 staged file (detached HEAD)");
        remove(name);
    }

    #[test]
    fn a_failing_hook_fails_the_commit_with_its_words() {
        if !has_git() || cfg!(windows) {
            return;
        }
        let name = "pc_git_remote_commit_hook";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        commit_as_test_user(&work);
        let hook = work.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho 'hook says no' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(work.join("b.txt"), "b\n").unwrap();
        git(&work, &["add", "b.txt"]);
        let head = git(&work, &["rev-parse", "HEAD"]);
        let Next::Commit(prep) = prepare(Op::Commit, &work) else {
            panic!("no dialog");
        };
        let request = prep.request("Add b");
        let outcome = run(&request).unwrap();
        assert!(!outcome.success, "{outcome:?}");
        assert_eq!(
            result(&request, &outcome),
            Err(
                "Git Commit failed: hook says no (all of git's output in Show Logs, Ctrl+L)"
                    .to_string()
            )
        );
        assert_eq!(git(&work, &["rev-parse", "HEAD"]), head);
        remove(name);
    }

    #[test]
    fn the_error_box_gets_git_s_words_without_hints_and_cut_short() {
        let outcome = Outcome {
            success: false,
            stdout: String::new(),
            stderr: "hint: Diverging branches\nhint: more\nfatal: Not possible to fast-forward, aborting.\n"
                .to_string(),
            head_before: None,
            head_after: None,
            short_after: None,
            behind: None,
        };
        assert_eq!(
            short_error(&outcome),
            "fatal: Not possible to fast-forward, aborting."
        );
        // Long: the end stays, where git says why, in its own language.
        let long = Outcome {
            stderr: format!(
                "Z /tmp/origin\n{}\nwskazówka: coś\nfatal: Nie da się przewinąć, przerywanie.\n",
                "x".repeat(SHORT_ERROR + 50)
            ),
            ..outcome
        };
        let short = short_error(&long);
        assert_eq!(short.chars().count(), SHORT_ERROR + 1);
        assert!(short.starts_with('\u{2026}'), "{short}");
        assert!(
            short.ends_with("fatal: Nie da się przewinąć, przerywanie."),
            "{short}"
        );
    }
}
