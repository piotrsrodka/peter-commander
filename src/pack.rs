//! Pack (File > Pack...): marked files and directories, with all under
//! them, into a new zip, tar or tar.gz beside them, in the same directory —
//! and the dialog's state, which names it and picks the format.
//!
//! Paths in the archive are relative to the directory the items are in
//! (`dir/sub/file`, always with `/`); directories are entries of their own,
//! so empty ones come back out too. Modification times and the Unix
//! permission bits go in: tar always, zip as its Unix attributes.
//!
//! Symlinks are stored as symlinks in a tar. A zip can't hold them in a way
//! every reader understands (and PC's own leaves them out), and following
//! them could pack a whole tree from elsewhere — or loop — so a zip leaves
//! them out, noting each in the log. Devices, sockets and FIFOs are left out
//! of both (reading a FIFO would wait forever).
//!
//! The archive is written under a temporary name beside the target and
//! renamed onto it only once complete: cancelled or failed, the temporary
//! file is deleted and whatever was at the target stays as it was. The
//! archive being written is never packed into itself, should it land inside
//! a packed directory.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf, is_separator};

use anyhow::{Result, anyhow, bail};

use crate::archive::Format;
use crate::fs_ops::{self, Cancelled, Monitor};
use crate::transfer::TextField;

/// What packing left out, as notes for the log (`dir/link: ...`).
#[derive(Debug, Default)]
pub struct Packed {
    pub left_out: Vec<String>,
}

/// The temporary name `target` is written under until it's complete: a
/// hidden file beside it, which a reload may show meanwhile.
pub fn partial_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    target.with_file_name(format!(".{name}.pc-part"))
}

/// Packs `items` — `(name in the archive, path on disk)`, the name being
/// the item's own — into a new archive at `target`, replacing a file there
/// only once the new one is complete. Cancelling (through `monitor`) fails
/// with `fs_ops::Cancelled`; any error stops it all. Either way nothing of
/// the new archive is left.
pub fn pack(
    items: &[(String, PathBuf)],
    target: &Path,
    format: Format,
    monitor: Monitor,
) -> Result<Packed> {
    if let Some((name, _)) = items
        .iter()
        .find(|(_, src)| fs_ops::is_same_path(src, target))
    {
        bail!("{name} is what's being compressed: give the archive another name");
    }
    let partial = partial_path(target);
    let file = create_new(&partial)?;
    let written =
        write_archive(file, items, target, &partial, format, monitor).and_then(|packed| {
            fs::rename(&partial, target)?;
            Ok(packed)
        });
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map_err(|err| {
        if monitor.check_cancelled().is_err() {
            Cancelled.into()
        } else {
            err
        }
    })
}

/// A new, empty file at `path`, never through something already there (a
/// stale partial file, or a link put in its place, is removed first).
pub(crate) fn create_new(path: &Path) -> Result<File> {
    let open = || OpenOptions::new().write(true).create_new(true).open(path);
    match open() {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            fs::remove_file(path)?;
            Ok(open()?)
        }
        other => Ok(other?),
    }
}

fn write_archive(
    file: File,
    items: &[(String, PathBuf)],
    target: &Path,
    partial: &Path,
    format: Format,
    monitor: Monitor,
) -> Result<Packed> {
    let mut sink: Box<dyn Sink> = match format {
        Format::Zip => Box::new(ZipSink(zip::ZipWriter::new(BufWriter::new(Quiet::new(
            file,
        ))))),
        Format::TarGz => Box::new(TarSink::new(
            flate2::write::GzEncoder::new(BufWriter::new(file), flate2::Compression::default()),
            |gz| {
                gz.finish()?
                    .into_inner()
                    .map_err(io::IntoInnerError::into_error)?;
                Ok(())
            },
        )),
        // Not in `Format::PACKABLE`: PC only opens and extracts these.
        Format::Tar | Format::TarXz => {
            bail!("Compress doesn't make {} archives", format.label())
        }
    };
    let mut walk = Walk {
        sink: sink.as_mut(),
        monitor,
        target,
        partial,
        packed: Packed::default(),
    };
    for (name, src) in items {
        walk.add(src, std::slice::from_ref(name))?;
    }
    let packed = walk.packed;
    sink.finish()?;
    Ok(packed)
}

/// One archive being written, whatever its format.
trait Sink {
    fn dir(&mut self, parts: &[String], meta: &fs::Metadata) -> Result<()>;
    fn file(&mut self, parts: &[String], meta: &fs::Metadata, data: &mut dyn Read) -> Result<()>;
    /// Returns whether the link went in.
    fn symlink(&mut self, parts: &[String], meta: &fs::Metadata, to: &Path) -> Result<bool>;
    fn finish(self: Box<Self>) -> Result<()>;
}

/// Goes through the items, putting each file, directory and link into the
/// sink.
struct Walk<'a, 'm> {
    sink: &'a mut dyn Sink,
    monitor: Monitor<'m>,
    /// The archive itself, under its final and its temporary name.
    target: &'a Path,
    partial: &'a Path,
    packed: Packed,
}

impl Walk<'_, '_> {
    fn add(&mut self, path: &Path, parts: &[String]) -> Result<()> {
        self.monitor.check_cancelled()?;
        let shown = parts.join("/");
        let meta = fs::symlink_metadata(path).map_err(|err| anyhow!("{shown}: {err}"))?;
        let kind = meta.file_type();
        if kind.is_dir() {
            self.sink.dir(parts, &meta)?;
            let mut children: Vec<_> = fs::read_dir(path)
                .and_then(|entries| entries.collect::<io::Result<Vec<_>>>())
                .map_err(|err| anyhow!("{shown}: {err}"))?
                .into_iter()
                .map(|entry| entry.file_name())
                .collect();
            children.sort();
            for child in children {
                let mut child_parts = parts.to_vec();
                child_parts.push(child.to_string_lossy().into_owned());
                self.add(&path.join(&child), &child_parts)?;
            }
        } else if kind.is_file() {
            // The archive is never packed into itself. The one it replaces
            // was counted in the totals, so the bar still ends full; the
            // new one wasn't there yet when they were counted.
            if is_same(self.partial, path) {
                return Ok(());
            }
            if is_same(self.target, path) {
                self.monitor.report(path, meta.len());
                self.monitor.file_done();
                return Ok(());
            }
            let file = File::open(path).map_err(|err| anyhow!("{shown}: {err}"))?;
            let mut data = Progress {
                inner: file.take(meta.len()),
                monitor: self.monitor,
                path,
                read: 0,
            };
            self.sink
                .file(parts, &meta, &mut data)
                .map_err(|err| anyhow!("{shown}: {err}"))?;
            if data.read != meta.len() {
                bail!("{shown}: it got shorter while being compressed");
            }
            self.monitor.file_done();
        } else if kind.is_symlink() {
            let to = fs::read_link(path).map_err(|err| anyhow!("{shown}: {err}"))?;
            if !self
                .sink
                .symlink(parts, &meta, &to)
                .map_err(|err| anyhow!("{shown}: {err}"))?
            {
                self.packed
                    .left_out
                    .push(format!("{shown}: a symlink, which a zip leaves out"));
            }
            self.monitor.file_done();
        } else {
            self.packed
                .left_out
                .push(format!("{shown}: not a file or directory, left out"));
        }
        Ok(())
    }
}

/// Whether `path` is `own`: by name first, which is cheap, then the
/// directories it's in.
fn is_same(own: &Path, path: &Path) -> bool {
    own.file_name() == path.file_name() && fs_ops::is_same_path(own, path)
}

/// A file's data on its way into the archive: reports progress and fails
/// once cancelled, also in the middle of one big file.
struct Progress<'a, 'm> {
    inner: io::Take<File>,
    monitor: Monitor<'m>,
    path: &'a Path,
    read: u64,
}

impl Read for Progress<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.monitor.check_cancelled().is_err() {
            // Not `Interrupted`, which readers retry.
            return Err(io::Error::other(Cancelled));
        }
        let count = self.inner.read(buf)?;
        self.read += count as u64;
        self.monitor.report(self.path, count as u64);
        Ok(count)
    }
}

/// The permission bits of `meta`, where the platform has them.
fn mode_of(meta: &fs::Metadata) -> Option<u32> {
    fs_ops::permission_bits(meta)
}

struct ZipSink(zip::ZipWriter<BufWriter<Quiet>>);

/// The file a zip is written to. A `ZipWriter` dropped unfinished — when
/// packing stops on an error — finishes the archive itself, and prints to
/// the terminal (over the screen) if that fails, as it would on a full
/// disk. So after the first failed write or seek this only pretends to
/// write: the archive is deleted anyway, and the error has already gone up.
struct Quiet {
    file: File,
    /// Where the writing is, and how long the file is, while pretending.
    pos: u64,
    len: u64,
    failed: bool,
}

impl Quiet {
    fn new(file: File) -> Self {
        Quiet {
            file,
            pos: 0,
            len: 0,
            failed: false,
        }
    }

    fn check<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        self.failed |= result.is_err();
        result
    }
}

impl Write for Quiet {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let count = if self.failed {
            buf.len()
        } else {
            let written = self.file.write(buf);
            self.check(written)?
        };
        self.pos += count as u64;
        self.len = self.len.max(self.pos);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.failed {
            return Ok(());
        }
        let flushed = self.file.flush();
        self.check(flushed)
    }
}

impl io::Seek for Quiet {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        if !self.failed {
            let sought = self.file.seek(to);
            self.pos = self.check(sought)?;
            return Ok(self.pos);
        }
        let from = |base: u64, by: i64| base.checked_add_signed(by).unwrap_or(0);
        self.pos = match to {
            io::SeekFrom::Start(at) => at,
            io::SeekFrom::Current(by) => from(self.pos, by),
            io::SeekFrom::End(by) => from(self.len, by),
        };
        Ok(self.pos)
    }
}

impl ZipSink {
    fn options(meta: &fs::Metadata) -> zip::write::SimpleFileOptions {
        let mut options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(meta.modified().ok().and_then(zip_time).unwrap_or_default());
        if let Some(mode) = mode_of(meta) {
            options = options.unix_permissions(mode);
        }
        options
    }
}

/// A modification time as a zip's DOS date and time: the local time, as
/// zips keep it — `None` before 1980 or after 2107, which it can't hold.
fn zip_time(time: std::time::SystemTime) -> Option<zip::DateTime> {
    use chrono::{Datelike, Timelike};
    let local = chrono::DateTime::<chrono::Local>::from(time);
    zip::DateTime::from_date_and_time(
        u16::try_from(local.year()).ok()?,
        local.month() as u8,
        local.day() as u8,
        local.hour() as u8,
        local.minute() as u8,
        local.second() as u8,
    )
    .ok()
}

impl Sink for ZipSink {
    fn dir(&mut self, parts: &[String], meta: &fs::Metadata) -> Result<()> {
        self.0
            .add_directory(format!("{}/", parts.join("/")), Self::options(meta))?;
        Ok(())
    }

    fn file(&mut self, parts: &[String], meta: &fs::Metadata, data: &mut dyn Read) -> Result<()> {
        // Past 4 GiB a zip needs its Zip64 extension, which is otherwise
        // left out for readers without it — with room to spare, as a file
        // that doesn't compress comes out a little bigger.
        let options = Self::options(meta).large_file(meta.len() >= ZIP64_FROM);
        self.0.start_file(parts.join("/"), options)?;
        io::copy(data, &mut self.0)?;
        Ok(())
    }

    fn symlink(&mut self, _: &[String], _: &fs::Metadata, _: &Path) -> Result<bool> {
        Ok(false)
    }

    fn finish(self: Box<Self>) -> Result<()> {
        let out = self
            .0
            .finish()?
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        if out.failed {
            bail!("writing the archive failed");
        }
        Ok(())
    }
}

/// From which size a file goes into a zip with the Zip64 extension.
const ZIP64_FROM: u64 = 0xFF00_0000;

/// A tar over `W`: `close` finishes what's under the tar itself (the gzip
/// stream, the buffer), errors and all.
struct TarSink<W: Write> {
    tar: tar::Builder<W>,
    close: fn(W) -> io::Result<()>,
}

impl<W: Write> TarSink<W> {
    fn new(out: W, close: fn(W) -> io::Result<()>) -> Self {
        let mut tar = tar::Builder::new(out);
        tar.mode(tar::HeaderMode::Complete);
        TarSink { tar, close }
    }

    fn header(meta: &fs::Metadata) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.set_metadata_in_mode(meta, tar::HeaderMode::Complete);
        header
    }
}

/// An entry's path as the tar builder takes it (it writes `/` between the
/// parts on every platform).
fn tar_path(parts: &[String]) -> PathBuf {
    parts.iter().collect()
}

impl<W: Write> Sink for TarSink<W> {
    fn dir(&mut self, parts: &[String], meta: &fs::Metadata) -> Result<()> {
        let mut header = Self::header(meta);
        self.tar
            .append_data(&mut header, tar_path(parts), io::empty())?;
        Ok(())
    }

    fn file(&mut self, parts: &[String], meta: &fs::Metadata, data: &mut dyn Read) -> Result<()> {
        let mut header = Self::header(meta);
        self.tar.append_data(&mut header, tar_path(parts), data)?;
        Ok(())
    }

    fn symlink(&mut self, parts: &[String], meta: &fs::Metadata, to: &Path) -> Result<bool> {
        let mut header = Self::header(meta);
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        self.tar.append_link(&mut header, tar_path(parts), to)?;
        Ok(true)
    }

    fn finish(self: Box<Self>) -> Result<()> {
        let TarSink { tar, close } = *self;
        close(tar.into_inner()?)?;
        Ok(())
    }
}

/// The Pack dialog: the archive's name (editable), its format, and the
/// directory it goes into — or, once that name is taken, the question
/// whether to replace it.
pub struct PackDialog {
    /// `(name, full path)` of what's packed, as the pane listed them.
    pub items: Vec<(String, PathBuf)>,
    /// The active pane's directory, where the archive goes: beside what's
    /// packed.
    pub dest_dir: PathBuf,
    pub format: Format,
    pub field: TextField,
    /// The focus is on the name (see `Transfer::editing`).
    pub editing: bool,
    /// The focus is on the format row (when not on the name).
    pub on_format: bool,
    /// The archive's name is taken: asking whether to replace it.
    pub overwrite: bool,
}

impl PackDialog {
    /// `base` is what the archive is named after: the one item's name, or
    /// the directory of several.
    pub fn new(
        items: Vec<(String, PathBuf)>,
        dest_dir: PathBuf,
        base: &str,
        format: Format,
    ) -> Self {
        PackDialog {
            items,
            dest_dir,
            format,
            field: TextField::new(format!("{base}{}", format.extension())),
            editing: false,
            on_format: false,
            overwrite: false,
        }
    }

    /// Picks another format. A name still ending in the old format's
    /// extension gets the new one instead; one whose extension was edited
    /// away is left as typed.
    pub fn set_format(&mut self, format: Format) {
        let text = self.field.text();
        let old = self.format.extension();
        if text.len() > old.len()
            && text.is_char_boundary(text.len() - old.len())
            && text[text.len() - old.len()..].eq_ignore_ascii_case(old)
        {
            let stem = &text[..text.len() - old.len()];
            self.field = TextField::new(format!("{stem}{}", format.extension()));
        }
        self.format = format;
        self.overwrite = false;
    }

    /// The next (or previous) format Pack makes, round.
    pub fn step_format(&mut self, forward: bool) {
        let formats = Format::PACKABLE;
        let at = formats.iter().position(|&f| f == self.format).unwrap_or(0);
        let next = if forward {
            (at + 1) % formats.len()
        } else {
            (at + formats.len() - 1) % formats.len()
        };
        self.set_format(formats[next]);
    }

    /// Where the archive goes: the name typed, in `dest_dir`.
    pub fn target(&self) -> Result<PathBuf, String> {
        let name = self.field.text();
        if name.trim().is_empty() {
            return Err("The archive needs a name".to_string());
        }
        if name.contains(is_separator) || name == "." || name == ".." {
            return Err(format!(
                "\"{name}\" is not a file name: the archive goes into {}",
                self.dest_dir.display()
            ));
        }
        // PC itself goes by the extension: a tar.gz named `.zip` would
        // never open again.
        if let Some(named) = crate::archive::format_of(name)
            && named != self.format
        {
            if !Format::PACKABLE.contains(&named) {
                return Err(format!(
                    "\"{name}\" is a {} name, which Compress doesn't make: change it",
                    named.label()
                ));
            }
            return Err(format!(
                "\"{name}\" is a {} name, but {} is chosen: change one of them",
                named.label(),
                self.format.label()
            ));
        }
        Ok(self.dest_dir.join(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive;
    use crate::fs_ops::test_dir;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A directory to pack: `src/top.txt`, an executable `src/dir/run.sh`,
    /// `src/dir/sub/deep.txt` and an empty `src/dir/empty`.
    fn tree(dir: &Path) -> PathBuf {
        let src = dir.join("src");
        fs::create_dir_all(src.join("dir/sub")).unwrap();
        fs::create_dir_all(src.join("dir/empty")).unwrap();
        fs::write(src.join("top.txt"), "top").unwrap();
        fs::write(src.join("dir/run.sh"), "#!/bin/sh\necho hi\n").unwrap();
        fs::write(src.join("dir/sub/deep.txt"), "deep down").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(src.join("dir/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        src
    }

    fn items(src: &Path, names: &[&str]) -> Vec<(String, PathBuf)> {
        names
            .iter()
            .map(|name| (name.to_string(), src.join(name)))
            .collect()
    }

    fn names(archive: &archive::Archive, dir: &str) -> Vec<String> {
        let mut names: Vec<String> = archive
            .list(dir)
            .unwrap()
            .map(|item| {
                if item.is_dir {
                    format!("{}/", item.name())
                } else {
                    format!("{} {}", item.name(), item.size)
                }
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn packed_archives_read_back_in_every_format() {
        let dir = test_dir("pc_test_pack_formats");
        let src = tree(&dir);
        for format in Format::PACKABLE {
            let target = dir.join(format!("out{}", format.extension()));
            let packed = pack(
                &items(&src, &["dir", "top.txt"]),
                &target,
                format,
                Monitor::default(),
            )
            .unwrap();
            assert!(packed.left_out.is_empty(), "{format:?}");
            assert!(!partial_path(&target).exists(), "{format:?}");

            let archive = archive::index(&target, None).unwrap();
            assert_eq!(archive.skipped, 0, "{format:?}");
            assert_eq!(names(&archive, ""), ["dir/", "top.txt 3"], "{format:?}");
            assert_eq!(
                names(&archive, "dir"),
                ["empty/", "run.sh 18", "sub/"],
                "{format:?}"
            );
            assert!(names(&archive, "dir/empty").is_empty(), "{format:?}");
            assert_eq!(
                archive.read_prefix("dir/sub/deep.txt", 100, None).unwrap(),
                b"deep down",
                "{format:?}"
            );
            let file = archive.list("").unwrap().find(|i| !i.is_dir).unwrap();
            let modified = fs::metadata(src.join("top.txt"))
                .unwrap()
                .modified()
                .unwrap();
            let apart = file
                .modified
                .unwrap()
                .duration_since(modified)
                .unwrap_or_else(|err| err.duration());
            // A zip keeps time to two seconds.
            assert!(apart.as_secs() <= 2, "{format:?}: {apart:?}");

            // Extracted, the empty directory and the executable bit are
            // back.
            let out = dir.join(format!("x-{}", format.label()));
            let results = archive
                .extract(&[(String::new(), out.clone())], Monitor::default())
                .unwrap();
            assert!(results.iter().all(Result::is_ok), "{results:?}");
            assert!(out.join("dir/empty").is_dir(), "{format:?}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode(&out.join("dir/run.sh")), 0o755, "{format:?}");
                assert_eq!(
                    mode(&out.join("top.txt")),
                    mode(&src.join("top.txt")),
                    "{format:?}"
                );
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_inside_are_relative_with_forward_slashes() {
        let dir = test_dir("pc_test_pack_names");
        let src = tree(&dir);
        let target = dir.join("names.tar.gz");
        pack(
            &items(&src, &["dir"]),
            &target,
            Format::TarGz,
            Monitor::default(),
        )
        .unwrap();
        let gz = flate2::read::GzDecoder::new(File::open(&target).unwrap());
        let mut tar = tar::Archive::new(gz);
        let names: Vec<String> = tar
            .entries()
            .unwrap()
            .map(|entry| {
                // The tar crate writes a directory's name without the `/`
                // GNU tar ends it with; its entry type says what it is.
                let entry = entry.unwrap();
                let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
                if entry.header().entry_type().is_dir() {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .collect();
        // Closed before the directory goes, as Windows needs.
        drop(tar);
        assert_eq!(
            names,
            [
                "dir/",
                "dir/empty/",
                "dir/run.sh",
                "dir/sub/",
                "dir/sub/deep.txt"
            ]
        );

        let target = dir.join("names.zip");
        pack(
            &items(&src, &["dir"]),
            &target,
            Format::Zip,
            Monitor::default(),
        )
        .unwrap();
        let zip = zip::ZipArchive::new(File::open(&target).unwrap()).unwrap();
        let mut names: Vec<String> = zip
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        drop(zip);
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "dir/",
                "dir/empty/",
                "dir/run.sh",
                "dir/sub/",
                "dir/sub/deep.txt"
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_tar_keeps_symlinks_and_a_zip_leaves_them_out() {
        let dir = test_dir("pc_test_pack_links");
        let src = tree(&dir);
        std::os::unix::fs::symlink("sub/deep.txt", src.join("dir/link")).unwrap();

        let target = dir.join("links.tar.gz");
        let packed = pack(
            &items(&src, &["dir"]),
            &target,
            Format::TarGz,
            Monitor::default(),
        )
        .unwrap();
        assert!(packed.left_out.is_empty());
        let gz = flate2::read::GzDecoder::new(File::open(&target).unwrap());
        let mut tar = tar::Archive::new(gz);
        let link = tar
            .entries()
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.path_bytes().as_ref() == b"dir/link")
            .unwrap();
        assert!(link.header().entry_type().is_symlink());
        assert_eq!(
            link.link_name().unwrap().unwrap(),
            Path::new("sub/deep.txt")
        );
        drop(link);
        drop(tar);

        let target = dir.join("links.zip");
        let packed = pack(
            &items(&src, &["dir"]),
            &target,
            Format::Zip,
            Monitor::default(),
        )
        .unwrap();
        assert_eq!(packed.left_out.len(), 1);
        assert!(packed.left_out[0].starts_with("dir/link:"));
        let zip = zip::ZipArchive::new(File::open(&target).unwrap()).unwrap();
        assert!(!zip.file_names().any(|name| name.unwrap().contains("link")));
        drop(zip);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_archive_never_goes_into_itself() {
        let dir = test_dir("pc_test_pack_self");
        let src = tree(&dir);
        // Into a directory being packed, an old archive of that name
        // already there: neither it nor the one being written goes in.
        let target = src.join("dir/sub/all.tar.gz");
        fs::write(&target, "an old archive").unwrap();
        pack(
            &items(&src, &["dir"]),
            &target,
            Format::TarGz,
            Monitor::default(),
        )
        .unwrap();
        let archive = archive::index(&target, None).unwrap();
        assert_eq!(names(&archive, "dir/sub"), ["deep.txt 9"]);
        fs::remove_file(&target).unwrap();

        // The whole directory as one item, the archive written into it.
        let target = src.join("all.zip");
        let whole = vec![("src".to_string(), src.clone())];
        pack(&whole, &target, Format::Zip, Monitor::default()).unwrap();
        let archive = archive::index(&target, None).unwrap();
        assert_eq!(names(&archive, "src"), ["dir/", "top.txt 3"]);

        // Named after one of the items: refused, the item left alone.
        let err = pack(
            &items(&src, &["top.txt"]),
            &src.join("top.txt"),
            Format::Zip,
            Monitor::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("what's being compressed"), "{err}");
        assert_eq!(fs::read_to_string(src.join("top.txt")).unwrap(), "top");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelling_leaves_no_partial_archive_and_the_old_one_whole() {
        let dir = test_dir("pc_test_pack_cancel");
        let src = dir.join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("big.bin"), vec![b'x'; 4 * 1024 * 1024]).unwrap();
        for format in Format::PACKABLE {
            let target = dir.join(format!("big{}", format.extension()));
            fs::write(&target, "the old one").unwrap();
            let cancel = AtomicBool::new(false);
            // Cancelled once the first bytes are read.
            let on_progress = |_: &Path, _: u64| cancel.store(true, Ordering::Relaxed);
            let monitor = Monitor {
                cancel: Some(&cancel),
                on_progress: Some(&on_progress),
                on_file_done: None,
            };
            let result = pack(&items(&src, &["big.bin"]), &target, format, monitor);
            assert!(result.is_err_and(|err| err.is::<Cancelled>()), "{format:?}");
            assert!(!partial_path(&target).exists(), "{format:?}");
            assert_eq!(fs::read_to_string(&target).unwrap(), "the old one");
        }
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 3, "src and the two old archives only");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A zip that can't be written (a full disk, here a file opened only
    /// for reading) fails, and its writer, dropped unfinished, finishes
    /// without an error of its own to print over the screen.
    #[test]
    fn a_zip_that_cannot_be_written_fails_quietly() {
        let dir = test_dir("pc_test_pack_quiet");
        let path = dir.join("read-only.zip");
        fs::write(&path, "").unwrap();
        let meta = fs::metadata(&path).unwrap();
        let quiet = || Quiet::new(File::open(&path).unwrap());
        let mut sink = Box::new(ZipSink(zip::ZipWriter::new(BufWriter::new(quiet()))));
        let mut data: &[u8] = &[7; 100_000];
        let _ = sink.file(&["a".to_string()], &meta, &mut data);
        assert!(sink.finish().is_err());

        let mut zip = zip::ZipWriter::new(BufWriter::new(quiet()));
        let started = zip.start_file("a", zip::write::SimpleFileOptions::default());
        let written = zip.write_all(&[7; 100_000]).and_then(|()| zip.flush());
        assert!(started.is_err() || written.is_err());
        // What `Drop` does: now pretending, it gets through.
        let out = zip.finish().unwrap().into_inner().ok().unwrap();
        assert!(out.failed);
        drop(out);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unreadable_item_fails_it_all_and_leaves_nothing() {
        let dir = test_dir("pc_test_pack_error");
        let src = tree(&dir);
        let target = dir.join("broken.zip");
        let result = pack(
            &items(&src, &["top.txt", "missing"]),
            &target,
            Format::Zip,
            Monitor::default(),
        );
        assert!(result.is_err_and(|err| err.to_string().contains("missing")));
        assert!(!target.exists() && !partial_path(&target).exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_dialog_names_by_format_and_keeps_an_edited_name() {
        let mut dialog = PackDialog::new(Vec::new(), PathBuf::from("/d"), "photos", Format::Zip);
        assert_eq!(dialog.field.text(), "photos.zip");
        dialog.step_format(true);
        assert_eq!(
            (dialog.format, dialog.field.text()),
            (Format::TarGz, "photos.tar.gz")
        );
        // Two formats only: on round to zip, either way.
        dialog.step_format(true);
        assert_eq!(dialog.field.text(), "photos.zip");
        dialog.step_format(false);
        assert_eq!(dialog.field.text(), "photos.tar.gz");
        dialog.step_format(false);
        assert_eq!(dialog.field.text(), "photos.zip");

        // A new stem keeps following the format; an extension of its own
        // stays.
        dialog.field = TextField::new("holiday.zip".to_string());
        dialog.set_format(Format::TarGz);
        assert_eq!(dialog.field.text(), "holiday.tar.gz");
        dialog.field = TextField::new("holiday.bak".to_string());
        dialog.set_format(Format::Zip);
        assert_eq!(dialog.field.text(), "holiday.bak");

        assert_eq!(dialog.target(), Ok(Path::new("/d").join("holiday.bak")));
        dialog.set_format(Format::Zip);
        dialog.field = TextField::new("x.tgz".to_string());
        assert!(dialog.target().is_err(), "zip, not tar.gz");
        dialog.set_format(Format::TarGz);
        assert!(dialog.target().is_ok());
        // Opened, but never made: refused, whatever is chosen.
        for made_elsewhere in ["x.tar.xz", "x.tar", "X.TAR"] {
            for chosen in Format::PACKABLE {
                dialog.set_format(chosen);
                dialog.field = TextField::new(made_elsewhere.to_string());
                let refused = dialog.target().unwrap_err();
                assert!(refused.contains("Compress doesn't make"), "{refused}");
            }
        }
        for bad in ["", "  ", "a/b", ".."] {
            dialog.field = TextField::new(bad.to_string());
            assert!(dialog.target().is_err(), "{bad:?}");
        }
    }
}
