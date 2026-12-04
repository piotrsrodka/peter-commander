# Git

[← Documentation](README.md)

Git status in the listing, the Git Changes view (Ctrl+G), Git Fetch, Pull,
Commit and Push, and diffs.

The git features need `git` in `PATH`; without it they are greyed out.

## Status in the listing

In a repository (Settings: Git status, on by default):

- a marker beside each changed name: **M** modified, **A** added,
  **R** renamed, **D** deleted, **?** untracked, **U** conflict; a directory
  shows what changed under it;
- ignored files are dimmed;
- the pane's status row shows the branch with ahead/behind counts (in
  bold yellow) and the repo's changes:
  `git: master ↑2 · 5 modified · 2 untracked`.

It's kept up to date when you `git add`, commit or check out elsewhere, e.g.
in a terminal.

## Git Changes

Ctrl+G (or Command > Git Changes) turns the pane into a list of the repo's
changed files, as VS Code's Source Control does, under **Staged**,
**Changes** and **Untracked** (a file both staged and changed is in both),
then **Unpushed**: the commits not on origin yet, and last **History**: the
branch's other commits, newest first, each with its short hash, subject and
how long ago it was made (`3 days ago`, from the author date).

| Key | Does |
|---|---|
| F3 | The row's diff in colour: staged, unstaged, or a new file in full |
| Enter | Goes to the file in its directory, in the listing; on a commit: its files (F3 shows a file's diff in it, `..` goes back) |
| F2 | Stages the file under the cursor; on a staged one: unstages it. The cursor stays in its group, on the next file (the one before, after the last), so F2 again goes on down the group; only a group left empty has it follow the file |
| F4 | Edits the file, while it's there |
| F8 | Asks, then discards the change (see below) |
| Shift+F8 | As F8, but an untracked or new file is deleted for good |
| Esc | Back to the listing as it was (Ctrl+G as well) |

- After Enter, the next Ctrl+G brings the view back as it was.
- History is read 100 commits at a time, off the UI thread: the next 100
  come once the cursor gets within a screenful of the end (its header shows
  `History (100+)` while there's more). It starts below the unpushed
  commits, without repeating them; with no upstream on origin it's the
  whole of HEAD's history. A new commit, pull, push or checkout reads it
  again from the top; an empty repo has none.
- F2 on a conflict whose file still has conflict markers asks first, as
  staging marks it resolved.
- F8: a change in the work tree goes back to what's staged, a staged file
  goes back to HEAD, and an untracked or newly added file goes to the trash
  (with Shift+F8, or with the trash setting off: deleted for good). F8 leaves
  conflicts and `git add -N` files alone, saying why.
- The key bar and File menu name View, Rename and Delete after what F3, F2
  and F8 do there.
- The view follows git by itself, and works with the Git status setting off
  too.
- Its title is the repository's name and branch, `myrepo (master ↑2)`,
  the branch in bold yellow as on the status row (below too), with
  `[Git Changes]` at the right end.
- A click on the path in its title copies the repository's root.

## Git Fetch, Pull, Commit and Push

The Command menu's git section reads Git Changes, Git Fetch, Git Pull, Git
Commit, Git Push. The last four work on the active pane's repository, from
the listing or the Git Changes view. They're grey outside a repository
(with the Git status setting off: where there's no `.git` here or above),
while one of them is running, and without git.

- **Git Fetch** asks nothing (it changes nothing in the work tree or the
  branch): it runs `git fetch` from the branch's upstream's remote (else
  `origin`, else the only remote). Done, it says
  `Fetched: origin/master is 3 commits ahead`, `Fetched: up to date`, or,
  with no upstream, `Fetched origin`; the status row's ↓ count follows.
  With no remote at all, a note says `No remote to fetch from`. pc never
  fetches on its own: only this does.
- **Git Commit** commits what's staged (F2 in Git Changes stages a file).
  With nothing staged, a note says
  `Nothing staged to commit (F2 in Git Changes stages a file)`. Otherwise
  the Git Commit dialog says `Commit 3 staged files on master` and asks for
  the message (one line; Commit or Cancel; an empty one is refused:
  `Type a commit message first`), then runs `git commit -m <message>`.
  Done, it says `Committed abc1234: <the message's start>`, and Git Changes
  shows the commit under Unpushed. Hooks run as usual; a failing one stops
  the commit and its words are in the error box.
- **Git Push** asks first: `Push 3 commits to origin/master?` (Push or
  Cancel), then runs `git push`. With nothing ahead of the upstream it just
  says `Nothing to push`. A branch with no upstream yet:
  `master has no upstream yet. Push it and set upstream origin/master?`
  runs `git push -u origin master` (with no `origin` remote, a note says
  there's nowhere to push to). The count is as of the last fetch or push.
- **Git Pull** asks `Pull origin/master (fast-forward only)?`, then runs
  `git pull --ff-only --no-rebase`. Done, it says
  `Pulled: fast-forward to abc1234` or `Already up to date`. If the branches
  have diverged, git refuses, and its message is in the error box.
- On a detached HEAD, or with no upstream to pull from, a note says so.
- Git runs in the background: `Fetch…`, `Pull…`, `Commit…` or `Push…`
  shows on the menu bar while it does, and the panes and git status are
  read again once it's done. Its whole output goes to the log (Command > Show Logs, Ctrl+L).
- Git never asks for anything here: no password or passphrase prompt
  (`GIT_TERMINAL_PROMPT=0`, no askpass, ssh in batch mode unless you set
  `GIT_SSH_COMMAND` or `GIT_SSH` yourself). Use an ssh agent or a
  credential helper; without one, the fetch, push or pull fails with git's
  message. No editor opens for a commit either (`GIT_EDITOR=true`).

## Diffs

- F3 on a changed file in the normal listing shows its diff with HEAD. With
  the keyboard on the quick view, F3 goes on to the file's text and hex, and
  back (see [Quick view](quick-view.md#changed-files-diffs)).
- Diffs are readable by default: no `+`/`-` or git's headers, added and
  removed lines in green and red text, unchanged ones with their code
  coloured, hunks parted by a `── line 12` line.
- Ctrl+D switches to git's own diff and back; Settings (Readable diff /
  Git diff) picks the one to start with.
- Ctrl+G in a diff goes to a line of the new file.
- Line numbers (Settings) show in diffs too.
