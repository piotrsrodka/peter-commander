# Archives

[← Documentation](README.md)

Browsing zip and tar archives like directories, unpacking them, compressing
files, and single `.gz`/`.xz` files.

## Browsing

Enter on a `.zip`, `.tar`, `.tar.gz`/`.tgz` or `.tar.xz`/`.txz` opens it
like a directory, read-only: the title shows `foo.zip/sub/dir`. Enter goes
into its directories; `..` at its top goes back, with the cursor on the
archive file.

| Key | Inside an archive |
|---|---|
| F5 | Copies the marked or selected files out of the archive |
| F3 | Quick view of a file in it (hex: the first 1 MB) |

- Nothing changes an archive: F2, F4, F6, F7, F8 and New File are greyed
  out inside one, and copy or move into one are too.
- F5 on an archive file outside it copies the file itself.
- An archive inside an archive: copy it out first (F5) to open it.
- Archives are always listed flat, also in [tree view](panes.md#tree-view).

## Decompressing

File > Decompress unpacks the archive under the cursor beside it, into a
directory named after it (`foo/` for `foo.tar.gz`); an archive of a single
directory or file gives just that. If it's there already, it asks first.

Links, devices and names that would land outside the target (absolute or
with `..`) are left out, never extracted.

## Compressing

File > Compress... packs the marked entries (or the one under the cursor)
into a new zip or tar.gz beside them, in this directory, in the background
with a progress bar.

- It's named after the entry (or this directory, for several); typing edits
  the name.
- The format row is between the name and the buttons (Up/Down): Left/Right
  there pick zip or tar.gz, and the name's extension follows. The format
  picked is offered first next time.
- Directories go in with everything under them, the paths starting here
  (`photos/sub/a.jpg`); dates and permissions are kept.
- A tar.gz keeps symlinks as links, a zip leaves them out; devices and FIFOs
  never go in (what's left out is in the log, Ctrl+L).
- A name already taken asks first: Overwrite or Cancel.
- Cancelled or failed, nothing is written and an old file of that name
  stays. Done, the cursor is on the new archive.

## Single compressed files

- F3 on a single compressed file (`data.json.xz`, `notes.txt.gz`) shows it
  decompressed, read-only: the first 1 MB of what it unpacks to.
- Enter there only says so: it's one file, not an archive.
- File > Decompress writes it out beside it as `data.json`, keeping the
  original, in the background with a progress bar. The path can be changed;
  if `data.json` is there already, it asks before replacing it.
