# Git

[← Documentation](README.md)

Git status in the listing, the Git Changes view (Ctrl+G), and diffs.

The git features need `git` in `PATH`; without it they are greyed out.

## Status in the listing

In a repository (Settings: Git status, on by default):

- a marker beside each changed name: **M** modified, **A** added,
  **R** renamed, **D** deleted, **?** untracked, **U** conflict; a directory
  shows what changed under it;
- ignored files are dimmed;
- the pane's status row shows the branch with ahead/behind counts and the
  repo's changes: `git: master ↑2 · 5 modified · 2 untracked`.

It's kept up to date when you `git add`, commit or check out elsewhere, e.g.
in a terminal.

## Git Changes

Ctrl+G (or Command > Git Changes) turns the pane into a list of the repo's
changed files, as VS Code's Source Control does, under **Staged**,
**Changes** and **Untracked** (a file both staged and changed is in both),
then **Unpushed**: the commits not on origin yet.

| Key | Does |
|---|---|
| F3 | The row's diff in colour: staged, unstaged, or a new file in full |
| Enter | Goes to the file in its directory, in the listing; on a commit: its files (F3 shows a file's diff in it, `..` goes back) |
| F2 | Stages the file under the cursor; on a staged one: unstages it |
| F4 | Edits the file, while it's there |
| F8 | Asks, then discards the change (see below) |
| Shift+F8 | As F8, but an untracked or new file is deleted for good |
| Esc | Back to the listing as it was (Ctrl+G as well) |

- After Enter, the next Ctrl+G brings the view back as it was.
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
- A click on the path in its title copies the repository's root.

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
