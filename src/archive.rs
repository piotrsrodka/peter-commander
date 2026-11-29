//! Archives as read-only directories: an index of what's inside a zip,
//! tar, tar.gz or tar.xz (built once per archive and kept while it stays
//! the same), and the two ways anything comes out of one — the start of a
//! file for the quick view, and extracting entries onto the disk.
//!
//! Nothing here ever writes into an archive. Entry names are checked once,
//! when indexed (and again as a tar stream is read for extraction): an
//! absolute path, a `..` or anything else that isn't a plain name is left
//! out, so no entry can land outside where it's extracted to. Symlinks and
//! hard links are left out too — nothing is extracted through one.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow, bail};

use crate::fs_ops::{Monitor, TreeSize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    /// Opened and extracted only: Pack doesn't make it.
    Tar,
    TarGz,
    /// Opened and extracted only: Pack doesn't make it.
    TarXz,
}

impl Format {
    /// The formats Pack makes, in the order its dialog offers them.
    pub const PACKABLE: [Format; 2] = [Format::Zip, Format::TarGz];

    /// The format's name, as Pack's dialog shows it and remembers it.
    pub fn label(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::TarGz => "tar.gz",
            Format::TarXz => "tar.xz",
            Format::Tar => "tar",
        }
    }

    /// A format Pack makes, by its label; `None` for any other (a `tar`
    /// remembered from before Pack stopped making it, say).
    pub fn from_label(label: &str) -> Option<Format> {
        Format::PACKABLE
            .into_iter()
            .find(|format| format.label() == label)
    }

    /// The extension Pack gives an archive of this format.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Zip => ".zip",
            Format::TarGz => ".tar.gz",
            Format::TarXz => ".tar.xz",
            Format::Tar => ".tar",
        }
    }
}

/// Name endings PC opens as archives, longest first so `.tar.gz` wins over
/// a plain `.gz`-less `.tar` check.
const SUFFIXES: &[(&str, Format)] = &[
    (".tar.gz", Format::TarGz),
    (".tgz", Format::TarGz),
    (".tar.xz", Format::TarXz),
    (".txz", Format::TarXz),
    (".tar", Format::Tar),
    (".zip", Format::Zip),
];

/// The archive format `name` says it is, by its extension (any case).
pub fn format_of(name: &str) -> Option<Format> {
    let lower = name.to_lowercase();
    SUFFIXES
        .iter()
        .find(|(suffix, _)| lower.len() > suffix.len() && lower.ends_with(suffix))
        .map(|&(_, format)| format)
}

/// What File > Extract names the directory an archive is unpacked into:
/// its name without the archive extension (`foo.tar.gz` → `foo`).
pub fn extract_dir_name(name: &str) -> String {
    let lower = name.to_lowercase();
    SUFFIXES
        .iter()
        .find(|(suffix, _)| lower.len() > suffix.len() && lower.ends_with(suffix))
        .map(|(suffix, _)| name[..name.len() - suffix.len()].to_string())
        .unwrap_or_else(|| format!("{name}.d"))
}

/// A single file compressed on its own, not a tar (`data.json.xz`,
/// `notes.txt.gz`): no archive to open, but F3 shows it decompressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compressed {
    Gz,
    Xz,
}

impl Compressed {
    /// What the quick view's title says it shows.
    pub fn view_label(self) -> &'static str {
        match self {
            Compressed::Gz => "gz, decompressed",
            Compressed::Xz => "xz, decompressed",
        }
    }
}

/// Whether `name` is a single compressed file, and its name without the
/// compressor's extension (`data.json`). Tars (`.tar.gz`, `.tgz`,
/// `.tar.xz`, `.txz`) are archives, not this.
pub fn compressed_of(name: &str) -> Option<(Compressed, &str)> {
    if format_of(name).is_some() {
        return None;
    }
    let (inner, ext) = name.rsplit_once('.')?;
    let kind = if ext.eq_ignore_ascii_case("gz") {
        Compressed::Gz
    } else if ext.eq_ignore_ascii_case("xz") {
        Compressed::Xz
    } else {
        return None;
    };
    (!inner.is_empty()).then_some((kind, inner))
}

/// The most an xz block's decoder may take, in KiB: `xz -9` needs about
/// 65 MiB. A header asking for a dictionary of gigabytes is refused before
/// anything is allocated, rather than taking the memory.
const XZ_MEMORY_LIMIT_KIB: u32 = 256 * 1024;

/// The first `limit` bytes (or all, if fewer) of the single compressed
/// file at `path`, decompressed — never more, however much it would
/// unpack to. Concatenated gzip members and xz streams are read as one,
/// as `gzip -d` and `xz -d` do. Read to its end, its checksums and
/// trailer are checked: damaged or cut short, it's an error.
pub fn read_decompressed_prefix(path: &Path, kind: Compressed, limit: usize) -> Result<Vec<u8>> {
    let reader = decoder(BufReader::new(File::open(path)?), kind);
    let mut buf = Vec::new();
    match reader.take(limit as u64).read_to_end(&mut buf) {
        Ok(_) => Ok(buf),
        Err(err) => Err(decompress_error(err)),
    }
}

/// What reads a single compressed file's data decompressed out of `raw`:
/// concatenated gzip members and xz streams as one, as `gzip -d` and
/// `xz -d` do.
fn decoder<'a>(raw: impl Read + 'a, kind: Compressed) -> Box<dyn Read + 'a> {
    match kind {
        Compressed::Gz => Box::new(flate2::read::MultiGzDecoder::new(raw)),
        Compressed::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(
            raw,
            true,
            XZ_MEMORY_LIMIT_KIB,
        )),
    }
}

/// What a decompressor's read error is said to be.
fn decompress_error(err: io::Error) -> anyhow::Error {
    if err.kind() == io::ErrorKind::OutOfMemory {
        anyhow!(
            "Needs over {} MiB of memory to decompress",
            XZ_MEMORY_LIMIT_KIB / 1024
        )
    } else {
        anyhow!(err).context("The file is damaged or cut short")
    }
}

/// Counts what's read through it as progress of `src` on `monitor`.
struct ReportRead<'a, R> {
    inner: R,
    src: &'a Path,
    monitor: Monitor<'a>,
}

impl<R: Read> Read for ReportRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.monitor.report(self.src, read as u64);
        Ok(read)
    }
}

/// File > Decompress on a single compressed file: `src` decompressed into
/// a new file at `target`, streamed (never all of it in memory), with the
/// source's modified time; `src` stays. Progress (through `monitor`) is
/// the compressed bytes read. Written under a partial name and renamed to
/// `target` (replacing a file there) only once whole, with its checksums
/// checked to the end: damaged, cut short or cancelled (which fails with
/// `fs_ops::Cancelled`), nothing of it is left and `target` is untouched.
pub fn decompress_file(
    src: &Path,
    kind: Compressed,
    target: &Path,
    monitor: Monitor,
) -> Result<()> {
    let meta = fs::metadata(src)?;
    // A pipe named `x.gz` would never end.
    if !meta.is_file() {
        bail!("Cannot decompress a special file (pipe, socket or device)");
    }
    if target.is_dir() {
        bail!(
            "{} is a directory: give another path to decompress to",
            target.display()
        );
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = crate::pack::partial_path(target);
    let file = crate::pack::create_new(&partial)?;
    let written = write_decompressed(src, kind, file, monitor).and_then(|()| {
        crate::fs_ops::preserve_modified(&meta, &partial);
        fs::rename(&partial, target)?;
        Ok(())
    });
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map_err(|err| {
        if monitor.check_cancelled().is_err() {
            crate::fs_ops::Cancelled.into()
        } else {
            err
        }
    })
}

/// The decompressing itself, chunk by chunk into `file`: read errors are
/// the data's (damaged), write errors the disk's, said as they are.
fn write_decompressed(src: &Path, kind: Compressed, file: File, monitor: Monitor) -> Result<()> {
    let raw = ReportRead {
        inner: File::open(src)?,
        src,
        monitor,
    };
    let mut reader = decoder(BufReader::with_capacity(64 * 1024, raw), kind);
    let mut writer = io::BufWriter::new(file);
    let mut buf = vec![0; 64 * 1024];
    loop {
        monitor.check_cancelled()?;
        let read = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(decompress_error(err)),
        };
        writer.write_all(&buf[..read])?;
    }
    writer.flush()?;
    Ok(())
}

/// One file or directory inside an archive.
#[derive(Debug, Clone)]
pub struct Item {
    /// Its path inside the archive, `/`-separated, with no leading or
    /// trailing slash (`sub/dir/file.txt`).
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Unix permission bits, where the archive has them.
    mode: Option<u32>,
    /// Where its data is: a zip's index of it, or which entry of a tar it
    /// is (counting from 0, in the order they're read). `None` for
    /// directories.
    data_at: Option<usize>,
}

impl Item {
    /// The last part of its path: what the pane lists.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// Fails unless the entry read now — its safe path and size — is the one
/// `item` was indexed from. Entries are found by position (a zip's index, a
/// tar's count), so an archive changed since its index was made could
/// otherwise hand over another entry's bytes.
const CHANGED: &str = "The archive has changed since it was read; try again";

fn check_same_entry(item: &Item, parts: Option<Vec<String>>, size: u64) -> Result<()> {
    if parts.is_some_and(|parts| parts.join("/") == item.path) && size == item.size {
        Ok(())
    } else {
        Err(anyhow!(CHANGED))
    }
}

/// `check_same_entry` for entry `idx` of a zip.
fn check_zip_entry<R: Read + Seek>(
    zip: &zip::ZipArchive<R>,
    idx: usize,
    item: &Item,
) -> Result<()> {
    let entry = zip.by_index_data(idx)?;
    let parts = entry
        .name()
        .ok()
        .and_then(|name| safe_components(&name, true));
    check_same_entry(item, parts, entry.size())
}

/// When an archive was indexed: a different modification time or size
/// means it's been changed, and is indexed again.
type Stamp = (Option<SystemTime>, u64);

fn stamp_of(path: &Path) -> io::Result<Stamp> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok((meta.modified().ok(), meta.len()))
}

/// An archive's index: every entry with a safe name, and which ones each
/// directory holds.
pub struct Archive {
    pub path: PathBuf,
    format: Format,
    stamp: Stamp,
    items: Vec<Item>,
    by_path: HashMap<String, usize>,
    /// Directory path (`""` for the top) → its items.
    children: HashMap<String, Vec<usize>>,
    /// Entries left out: unsafe names, links, devices.
    pub skipped: usize,
}

impl fmt::Debug for Archive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Archive")
            .field("path", &self.path)
            .field("items", &self.items.len())
            .finish()
    }
}

/// The last few archives indexed, so going in and out of one (or reloading
/// its listing, or previewing a file in it) doesn't index it all again.
static CACHE: Mutex<Vec<Arc<Archive>>> = Mutex::new(Vec::new());
// Tests index many archives at once, all into the one cache: kept for
// longer there, so none drops out of it while a test still counts on it.
const CACHE_SIZE: usize = if cfg!(test) { 256 } else { 4 };

/// The index of the archive at `path`, from the cache while the file is as
/// it was when indexed.
#[cfg(test)]
pub fn open(path: &Path) -> Result<Arc<Archive>> {
    match cached(path) {
        Some(hit) => Ok(hit),
        None => index(path, None),
    }
}

/// The cached index of the archive at `path`, if the file is still as it
/// was when indexed: a look at the file's metadata, nothing more, so this
/// is what the UI thread asks before indexing in the background.
pub fn cached(path: &Path) -> Option<Arc<Archive>> {
    let stamp = stamp_of(path).ok()?;
    let cache = CACHE.lock().ok()?;
    cache
        .iter()
        .find(|archive| archive.path == path && archive.stamp == stamp)
        .map(Arc::clone)
}

/// Indexes the archive at `path` from scratch, which for a gzipped tar
/// means reading all of it — so off the UI thread (`Background`) — and
/// puts the index in the cache. Setting `cancel` stops it part-way, with
/// `fs_ops::Cancelled`.
pub fn index(path: &Path, cancel: Option<&AtomicBool>) -> Result<Arc<Archive>> {
    let stamp = stamp_of(path)?;
    let format = format_of(&path.file_name().unwrap_or_default().to_string_lossy())
        .ok_or_else(|| anyhow!("Not an archive PC can open"))?;
    let archive = Arc::new(Archive::index(path, format, stamp, cancel)?);
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|cached| cached.path != path);
        cache.insert(0, Arc::clone(&archive));
        cache.truncate(CACHE_SIZE);
    }
    Ok(archive)
}

/// Work on a thread of its own — indexing an archive, reading a file out of
/// one — whose result the UI thread picks up when it's there
/// (`try_take`), redrawing meanwhile. Dropping it cancels the work: the
/// flag it was given is set, and whatever it still sends goes nowhere.
/// Nothing ever waits for the thread to end.
pub struct Background<T> {
    cancel: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<T>>,
}

impl<T: Send + 'static> Background<T> {
    pub fn spawn(work: impl FnOnce(&AtomicBool) -> Result<T> + Send + 'static) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, result) = mpsc::channel();
        let flag = Arc::clone(&cancel);
        thread::spawn(move || {
            let _ = send.send(work(&flag));
        });
        Background { cancel, result }
    }

    /// The result, once the work is done.
    pub fn try_take(&self) -> Option<Result<T>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(anyhow!("The reading stopped"))),
        }
    }

    /// The result if it comes within `timeout`: a moment's grace, so
    /// something quick shows at once instead of flashing "Reading…" first.
    pub fn wait(&self, timeout: Duration) -> Option<Result<T>> {
        match self.result.recv_timeout(timeout) {
            Ok(result) => Some(result),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Err(anyhow!("The reading stopped"))),
        }
    }
}

impl<T> Drop for Background<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A reader that fails once `cancel` is set, so reading through a big
/// archive stops within a buffer's worth of it — also in the middle of one
/// huge entry, which a check between entries would only see at its end.
struct CancelRead<'a, R> {
    inner: R,
    cancel: Option<&'a AtomicBool>,
}

impl<'a, R> CancelRead<'a, R> {
    fn new(inner: R, cancel: Option<&'a AtomicBool>) -> Self {
        CancelRead { inner, cancel }
    }

    fn check(&self) -> io::Result<()> {
        if self.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            // Not `Interrupted`, which readers retry.
            return Err(io::Error::other(crate::fs_ops::Cancelled));
        }
        Ok(())
    }
}

impl<R: Read> Read for CancelRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for CancelRead<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.check()?;
        self.inner.seek(pos)
    }
}

/// `fs_ops::Cancelled` for an error that is one, however it got wrapped
/// on its way out of a reader.
fn cancelled_or(err: anyhow::Error, cancel: Option<&AtomicBool>) -> anyhow::Error {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        crate::fs_ops::Cancelled.into()
    } else {
        err
    }
}

/// An entry name as path components, or `None` if it isn't safe to put
/// under a directory: absolute, with `..`, a drive or anything else that
/// isn't a plain name. `.` and empty parts are dropped, so `./a//b` is
/// `a/b`. Zips (made on Windows) may use `\` as the separator too.
fn safe_components(raw: &str, backslash_separates: bool) -> Option<Vec<String>> {
    if raw.contains('\0') {
        return None;
    }
    let raw = if backslash_separates {
        raw.replace('\\', "/")
    } else {
        raw.to_string()
    };
    if raw.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        // Exactly one plain name as this platform reads paths: rules out
        // `..`, `C:` and, on Windows, a part with a `\` in it.
        let mut components = Path::new(part).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(name)), None) if name == part => {}
            _ => return None,
        }
        parts.push(part.to_string());
    }
    (!parts.is_empty()).then_some(parts)
}

fn tar_time(seconds: u64) -> Option<SystemTime> {
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// A zip's DOS date and time, which is the local time where it was made.
fn zip_time(time: zip::DateTime) -> Option<SystemTime> {
    use chrono::TimeZone;
    let date = chrono::NaiveDate::from_ymd_opt(
        i32::from(time.year()),
        u32::from(time.month()),
        u32::from(time.day()),
    )?;
    let at = date.and_hms_opt(
        u32::from(time.hour()),
        u32::from(time.minute()),
        u32::from(time.second()),
    )?;
    let local = chrono::Local.from_local_datetime(&at).earliest()?;
    Some(SystemTime::from(local))
}

/// A tar, gzipped, xz-compressed or plain, read from the start.
fn tar_stream<'a>(
    path: &Path,
    format: Format,
    cancel: Option<&'a AtomicBool>,
) -> io::Result<tar::Archive<Box<dyn Read + 'a>>> {
    let file = BufReader::new(CancelRead::new(File::open(path)?, cancel));
    let reader: Box<dyn Read + 'a> = match format {
        Format::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        // Concatenated streams too, as `xz -d` reads them.
        Format::TarXz => Box::new(lzma_rust2::XzReader::new_mem_limit(
            file,
            true,
            XZ_MEMORY_LIMIT_KIB,
        )),
        Format::Tar | Format::Zip => Box::new(file),
    };
    Ok(tar::Archive::new(reader))
}

/// What a gzipped or xz-compressed tar whose data fails its checksums, or
/// that ends before its compressor's trailer, is said to be.
const DAMAGED: &str = "The archive is damaged or cut short";

/// Reads a compressed tar's stream on from where tar stopped — the zero
/// padding after its end marker, then the trailer — and throws it away, so
/// the decompressor checks what tar never reads: gzip's CRC32 and length,
/// xz's last blocks' checks and its index and footer. Without it an archive
/// with its tail cut off passes for whole. Stops when `monitor` is
/// cancelled, between chunks.
fn check_rest(rest: &mut dyn Read, monitor: Monitor) -> Result<()> {
    loop {
        monitor.check_cancelled()?;
        match io::copy(&mut (&mut *rest).take(CHUNK), &mut io::sink()) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(err) => return Err(anyhow!(err).context(DAMAGED)),
        }
    }
}

fn open_zip(path: &Path) -> Result<zip::ZipArchive<BufReader<File>>> {
    Ok(zip::ZipArchive::new(BufReader::new(File::open(path)?))?)
}

/// Builds an index as entries are read: a later entry of the same name
/// replaces an earlier one (as extracting them in order would), and the
/// directories a path goes through exist even if the archive never lists
/// them.
#[derive(Default)]
struct IndexBuilder {
    items: Vec<Item>,
    by_path: HashMap<String, usize>,
    skipped: usize,
}

impl IndexBuilder {
    fn add(&mut self, parts: &[String], mut item: Item) {
        for depth in 1..parts.len() {
            self.ensure_dir(&parts[..depth].join("/"));
        }
        item.path = parts.join("/");
        match self.by_path.get(&item.path) {
            // A directory listed after files were already put under it.
            Some(&idx) if item.is_dir && self.items[idx].is_dir => {
                let existing = &mut self.items[idx];
                existing.modified = item.modified.or(existing.modified);
                existing.mode = item.mode.or(existing.mode);
            }
            Some(&idx) => self.items[idx] = item,
            None => {
                self.by_path.insert(item.path.clone(), self.items.len());
                self.items.push(item);
            }
        }
    }

    fn add_tar<R: Read>(&mut self, entries: tar::Entries<'_, R>) -> io::Result<()> {
        for (at, entry) in entries.enumerate() {
            let entry = TarEntryInfo::of(&entry?);
            if entry.bookkeeping {
                continue;
            }
            let (Some(parts), Some(is_dir)) = (entry.parts, entry.is_dir) else {
                self.skipped += 1;
                continue;
            };
            self.add(
                &parts,
                Item {
                    path: String::new(),
                    is_dir,
                    size: if is_dir { 0 } else { entry.size },
                    modified: entry.mtime.and_then(tar_time),
                    mode: entry.mode,
                    data_at: (!is_dir).then_some(at),
                },
            );
        }
        Ok(())
    }

    fn ensure_dir(&mut self, path: &str) {
        if let Some(&idx) = self.by_path.get(path) {
            // A file of that name earlier, now with entries under it: the
            // directory wins, as it would on disk.
            self.items[idx].is_dir = true;
            return;
        }
        self.by_path.insert(path.to_string(), self.items.len());
        self.items.push(Item {
            path: path.to_string(),
            is_dir: true,
            size: 0,
            modified: None,
            mode: None,
            data_at: None,
        });
    }
}

impl Archive {
    fn index(
        path: &Path,
        format: Format,
        stamp: Stamp,
        cancel: Option<&AtomicBool>,
    ) -> Result<Archive> {
        Self::index_from(path, format, stamp, cancel).map_err(|err| cancelled_or(err, cancel))
    }

    fn index_from(
        path: &Path,
        format: Format,
        stamp: Stamp,
        cancel: Option<&AtomicBool>,
    ) -> Result<Archive> {
        let mut builder = IndexBuilder::default();
        match format {
            Format::Zip => {
                let zip = open_zip(path)?;
                for idx in 0..zip.len() {
                    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                        bail!(crate::fs_ops::Cancelled);
                    }
                    let entry = zip.by_index_data(idx)?;
                    let Some(parts) = entry
                        .name()
                        .ok()
                        .and_then(|name| safe_components(&name, true))
                    else {
                        builder.skipped += 1;
                        continue;
                    };
                    if entry.is_symlink() {
                        builder.skipped += 1;
                        continue;
                    }
                    let is_dir = entry.is_dir();
                    builder.add(
                        &parts,
                        Item {
                            path: String::new(),
                            is_dir,
                            size: if is_dir { 0 } else { entry.size() },
                            modified: entry.last_modified().and_then(zip_time),
                            mode: entry.unix_mode(),
                            data_at: (!is_dir).then_some(idx),
                        },
                    );
                }
            }
            // A plain tar can skip over the data it doesn't need; a
            // compressed one has to be read through.
            Format::Tar => {
                let mut tar = tar::Archive::new(CancelRead::new(File::open(path)?, cancel));
                builder.add_tar(tar.entries_with_seek()?)?;
            }
            Format::TarGz | Format::TarXz => {
                let mut tar = tar_stream(path, format, cancel)?;
                builder.add_tar(tar.entries()?)?;
                // Once, here, for every later read of the same file
                // (`is_current`): it's all been read through anyway.
                let monitor = Monitor {
                    cancel,
                    ..Monitor::default()
                };
                check_rest(&mut tar.into_inner(), monitor)?;
            }
        }
        let IndexBuilder {
            items,
            by_path,
            skipped,
        } = builder;
        let mut children: HashMap<String, Vec<usize>> = HashMap::new();
        children.insert(String::new(), Vec::new());
        for (idx, item) in items.iter().enumerate() {
            let parent = item
                .path
                .rsplit_once('/')
                .map_or(String::new(), |(parent, _)| parent.to_string());
            children.entry(parent).or_default().push(idx);
            if item.is_dir {
                children.entry(item.path.clone()).or_default();
            }
        }
        Ok(Archive {
            path: path.to_path_buf(),
            format,
            stamp,
            items,
            by_path,
            children,
            skipped,
        })
    }

    /// Whether the file on disk is still the one this index was made from.
    pub fn is_current(&self) -> bool {
        stamp_of(&self.path).is_ok_and(|stamp| stamp == self.stamp)
    }

    /// What directory `dir` (`""` for the top) holds, or `None` if there's
    /// no such directory in the archive.
    pub fn list(&self, dir: &str) -> Option<impl Iterator<Item = &Item>> {
        let children = self.children.get(dir)?;
        Some(children.iter().map(|&idx| &self.items[idx]))
    }

    pub fn is_dir(&self, path: &str) -> bool {
        path.is_empty() || self.children.contains_key(path)
    }

    /// Bytes and files under `path` (all of it for `""`), for a job's
    /// progress bar.
    pub fn tree_size(&self, path: &str) -> TreeSize {
        let mut size = TreeSize::default();
        for item in self.under(path) {
            if !item.is_dir {
                size.bytes += item.size;
                size.files += 1;
            }
        }
        size
    }

    /// `path` itself and everything below it (all of it for `""`).
    fn under<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a Item> + 'a {
        self.items
            .iter()
            .filter(move |item| relative_to(&item.path, path).is_some())
    }

    /// Up to `limit` bytes from the start of the file at `path`. Setting
    /// `cancel` stops the reading part-way, with `fs_ops::Cancelled`.
    pub fn read_prefix(
        &self,
        path: &str,
        limit: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>> {
        self.read_prefix_from(path, limit, cancel)
            .map_err(|err| cancelled_or(err, cancel))
    }

    fn read_prefix_from(
        &self,
        path: &str,
        limit: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>> {
        let item = self
            .by_path
            .get(path)
            .map(|&idx| &self.items[idx])
            .filter(|item| !item.is_dir)
            .ok_or_else(|| anyhow!("{path}: not in the archive"))?;
        let mut buf = Vec::new();
        match self.format {
            Format::Zip => {
                let mut zip = open_zip(&self.path)?;
                let idx = item.data_at.ok_or_else(|| anyhow!("{path}: no data"))?;
                check_zip_entry(&zip, idx, item)?;
                zip.by_index(idx)?
                    .take(limit as u64)
                    .read_to_end(&mut buf)?;
            }
            // Read up to that entry only — seeking past the others in a
            // plain tar.
            Format::Tar => {
                let mut tar = tar::Archive::new(CancelRead::new(File::open(&self.path)?, cancel));
                buf = nth_entry_prefix(tar.entries_with_seek()?, item, limit)?;
            }
            Format::TarGz | Format::TarXz => {
                let mut tar = tar_stream(&self.path, self.format, cancel)?;
                buf = nth_entry_prefix(tar.entries()?, item, limit)?;
            }
        }
        Ok(buf)
    }

    /// Extracts each target's entry — a file, or a directory with all
    /// under it (`""`: the whole archive) — to its `dest`, overwriting
    /// files already there and merging into directories, as Copy does.
    /// Returns how each target went, in order; `Err` for the lot only when
    /// cancelled (`fs_ops::Cancelled`) or when the archive can't be read
    /// at all.
    ///
    /// A tar is read through once for all targets.
    pub fn extract(
        &self,
        targets: &[(String, PathBuf)],
        monitor: Monitor,
    ) -> Result<Vec<Result<()>>> {
        let mut results: Vec<Result<()>> = targets.iter().map(|_| Ok(())).collect();
        // Directories first, so empty ones come out too.
        for (target, (inner, dest)) in targets.iter().enumerate() {
            if !self.by_path.contains_key(inner) && !inner.is_empty() {
                results[target] = Err(anyhow!("{inner}: not in the archive"));
                continue;
            }
            if self.is_dir(inner)
                && let Err(err) = self.make_dirs(inner, dest)
            {
                results[target] = Err(err);
            }
        }
        let place = |path: &str| -> Option<(usize, PathBuf)> {
            targets
                .iter()
                .enumerate()
                .find_map(|(target, (inner, dest))| {
                    let rest = relative_to(path, inner)?;
                    Some((target, join_safe(dest, rest)))
                })
        };
        match self.format {
            Format::Zip => {
                let mut zip = open_zip(&self.path)?;
                for item in self.items.iter().filter(|item| !item.is_dir) {
                    let Some((target, dest)) = place(&item.path) else {
                        continue;
                    };
                    if results[target].is_err() {
                        continue;
                    }
                    let Some(idx) = item.data_at else { continue };
                    let written = check_zip_entry(&zip, idx, item).and_then(|()| {
                        let mut entry = zip.by_index(idx)?;
                        write_entry(&mut entry, item, &dest, monitor)
                    });
                    if let Err(err) = written {
                        if err.is::<crate::fs_ops::Cancelled>() {
                            return Err(err);
                        }
                        results[target] = Err(anyhow!("{}: {err}", item.path));
                    }
                }
            }
            Format::Tar | Format::TarGz | Format::TarXz => {
                // Which entries of the stream to write, and where: only the
                // ones the index lists (the last of a name), and the
                // reading stops after the last of them.
                let mut wanted: HashMap<usize, (&Item, usize, PathBuf)> = HashMap::new();
                for item in self.items.iter().filter(|item| !item.is_dir) {
                    if let (Some(at), Some((target, dest))) = (item.data_at, place(&item.path)) {
                        wanted.insert(at, (item, target, dest));
                    }
                }
                let mut tar = tar_stream(&self.path, self.format, None)?;
                let mut stopped_early = false;
                for (at, entry) in tar.entries()?.enumerate() {
                    if wanted.is_empty() {
                        stopped_early = true;
                        break;
                    }
                    monitor.check_cancelled()?;
                    let mut entry = entry?;
                    let Some((item, target, dest)) = wanted.remove(&at) else {
                        continue;
                    };
                    if results[target].is_err() {
                        continue;
                    }
                    let info = TarEntryInfo::of(&entry);
                    let written = check_same_entry(item, info.parts, info.size)
                        .and_then(|()| write_entry(&mut entry, item, &dest, monitor));
                    if let Err(err) = written {
                        if err.is::<crate::fs_ops::Cancelled>() {
                            return Err(err);
                        }
                        results[target] = Err(anyhow!("{}: {err}", item.path));
                    }
                }
                // The archive ended before them: it's shorter than it was.
                for (item, target, _) in wanted.into_values() {
                    if results[target].is_ok() {
                        results[target] = Err(anyhow!("{}: {CHANGED}", item.path));
                    }
                }
                // The checksums at the end cover all that was written. The
                // index checked them for this very file, so reading the rest
                // of a big archive for them again is only worth it once it's
                // changed — or when there's little left to read anyway.
                if self.format != Format::Tar
                    && (!stopped_early || !self.is_current())
                    && let Err(err) = check_rest(&mut tar.into_inner(), monitor)
                {
                    if err.is::<crate::fs_ops::Cancelled>() {
                        return Err(err);
                    }
                    for result in results.iter_mut().filter(|result| result.is_ok()) {
                        *result = Err(anyhow!(DAMAGED));
                    }
                }
            }
        }
        Ok(results)
    }

    /// Creates `dest` for directory `inner` and every directory under it.
    fn make_dirs(&self, inner: &str, dest: &Path) -> Result<()> {
        make_dir(dest)?;
        for item in self.under(inner).filter(|item| item.is_dir) {
            if let Some(rest) = relative_to(&item.path, inner)
                && !rest.is_empty()
            {
                make_dir(&join_safe(dest, rest))?;
            }
        }
        Ok(())
    }
}

/// What indexing and extraction need of a tar entry: its safe path (`None`
/// if unsafe) and whether it's a directory (`None` for anything that's
/// neither a directory nor a regular file: links, devices, ...).
struct TarEntryInfo {
    /// Not a file at all: the archive's own `./`, or a header only there
    /// for others (pax, GNU long names) — neither listed nor counted as
    /// left out.
    bookkeeping: bool,
    parts: Option<Vec<String>>,
    is_dir: Option<bool>,
    size: u64,
    mtime: Option<u64>,
    mode: Option<u32>,
}

impl TarEntryInfo {
    fn of<R: Read>(entry: &tar::Entry<'_, R>) -> TarEntryInfo {
        let header = entry.header();
        let kind = header.entry_type();
        let is_dir = if kind.is_dir() {
            Some(true)
        } else if kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse() {
            Some(false)
        } else {
            None
        };
        let raw = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let is_top = kind.is_dir() && raw.split('/').all(|part| part.is_empty() || part == ".");
        TarEntryInfo {
            bookkeeping: is_top
                || kind.is_pax_global_extensions()
                || kind.is_pax_local_extensions()
                || kind.is_gnu_longname()
                || kind.is_gnu_longlink(),
            parts: safe_components(&raw, false),
            is_dir,
            size: entry.size(),
            mtime: header.mtime().ok(),
            mode: header.mode().ok(),
        }
    }
}

/// Up to `limit` bytes of `item`'s data, read from the tar entries it's
/// one of.
fn nth_entry_prefix<R: Read>(
    entries: tar::Entries<'_, R>,
    item: &Item,
    limit: usize,
) -> Result<Vec<u8>> {
    let at = item
        .data_at
        .ok_or_else(|| anyhow!("{}: no data", item.path))?;
    let entry = entries
        .enumerate()
        .find(|(idx, _)| *idx == at)
        .map(|(_, entry)| entry)
        .ok_or_else(|| anyhow!("{}: not found in the archive", item.path))??;
    let info = TarEntryInfo::of(&entry);
    check_same_entry(item, info.parts, info.size)?;
    let mut buf = Vec::new();
    entry.take(limit as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

/// `path` relative to `dir` (inner paths, `""` the top): `Some("")` for
/// `dir` itself, `None` if it isn't under it.
fn relative_to<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    if dir.is_empty() {
        return Some(path);
    }
    let rest = path.strip_prefix(dir)?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix('/')
    }
}

/// `dest` with an inner path's parts below it. Only ever given paths from
/// the index (or a tar entry checked the same way), whose parts are all
/// plain names.
fn join_safe(dest: &Path, rest: &str) -> PathBuf {
    let mut path = dest.to_path_buf();
    for part in rest.split('/').filter(|part| !part.is_empty()) {
        path.push(part);
    }
    path
}

/// The directory holding inner path `path` (`""` for one at the top).
pub fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// Inner path `name` in directory `dir`.
pub fn join_inner(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// The archive file's path with an inner path after it, as panes show it.
pub fn join_path(archive: &Path, inner: &str) -> PathBuf {
    join_safe(archive, inner)
}

impl Archive {
    /// The inner path of a path made by `join_path` (a pane's shown path),
    /// or `None` if it isn't one inside this archive.
    pub fn inner_of(&self, shown: &Path) -> Option<String> {
        let rest = shown.strip_prefix(&self.path).ok()?;
        let parts: Option<Vec<&str>> = rest
            .components()
            .map(|part| match part {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect();
        Some(parts?.join("/"))
    }
}

/// A directory at `path`, made if missing — never through a symlink: one
/// already in the destination could point anywhere.
fn make_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!("{} is a symlink: not extracting through it", path.display())
        }
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => bail!("{} exists and is not a directory", path.display()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                make_dir(parent)?;
            }
            fs::create_dir(path)?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

/// How much is written between progress reports and cancel checks.
const CHUNK: u64 = 1024 * 1024;

/// Writes one file's data to `dest`, replacing a file (or a symlink, as
/// itself, never what it points to) already there. A write cancelled or
/// failing part-way removes the half-written file.
fn write_entry(data: &mut dyn Read, item: &Item, dest: &Path, monitor: Monitor) -> Result<()> {
    monitor.check_cancelled()?;
    if let Some(parent) = dest.parent() {
        make_dir(parent)?;
    }
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.file_type().is_symlink() => fs::remove_file(dest)?,
        Ok(meta) if meta.is_dir() => bail!("{} is a directory", dest.display()),
        _ => {}
    }
    let mut file = File::create(dest)?;
    let written = (|| -> Result<()> {
        loop {
            monitor.check_cancelled()?;
            let copied = io::copy(&mut (&mut *data).take(CHUNK), &mut file)?;
            if copied == 0 {
                break;
            }
            monitor.report(dest, copied);
        }
        if let Some(modified) = item.modified {
            let _ = file.set_modified(modified);
        }
        Ok(())
    })();
    drop(file);
    if let Err(err) = written {
        let _ = fs::remove_file(dest);
        return Err(err);
    }
    #[cfg(unix)]
    if let Some(mode) = item.mode {
        use std::os::unix::fs::PermissionsExt;
        // Plain permission bits only: no setuid, setgid or sticky.
        let _ = fs::set_permissions(dest, fs::Permissions::from_mode(mode & 0o777));
    }
    monitor.file_done();
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fs_ops::test_dir;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    pub(crate) fn zip_with(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in files {
            if name.ends_with('/') {
                zip.add_directory(*name, options).unwrap();
            } else {
                zip.start_file(*name, options).unwrap();
                zip.write_all(data).unwrap();
            }
        }
        zip.finish().unwrap();
    }

    /// A tar entry header with `name` written as-is, however unsafe — the
    /// builder itself refuses `..` and absolute names.
    fn raw_header(name: &str, kind: tar::EntryType, size: u64) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(size);
        header.set_mode(0o644);
        header.set_mtime(1_700_000_000);
        let raw = &mut header.as_old_mut().name;
        raw.fill(0);
        raw[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        header
    }

    pub(crate) fn tar_with(path: &Path, gz: bool, entries: &[(&str, tar::EntryType, &[u8])]) {
        let format = if gz { Format::TarGz } else { Format::Tar };
        tar_as(path, format, entries);
    }

    /// A tar of `entries` at `path`, compressed as `format` says.
    pub(crate) fn tar_as(path: &Path, format: Format, entries: &[(&str, tar::EntryType, &[u8])]) {
        let file = File::create(path).unwrap();
        let writer: Box<dyn Write> = match format {
            Format::TarGz => Box::new(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::fast(),
            )),
            Format::TarXz => Box::new(
                lzma_rust2::XzWriter::new(file, lzma_rust2::XzOptions::with_preset(1))
                    .unwrap()
                    .auto_finish(),
            ),
            Format::Tar => Box::new(file),
            Format::Zip => panic!("not a tar"),
        };
        let mut tar = tar::Builder::new(writer);
        for (name, kind, data) in entries {
            let mut header = raw_header(name, *kind, data.len() as u64);
            if kind.is_symlink() {
                header.set_link_name("/etc").unwrap();
                header.set_cksum();
            }
            tar.append(&header, *data).unwrap();
        }
        tar.into_inner().unwrap().flush().unwrap();
    }

    fn names(archive: &Archive, dir: &str) -> Vec<String> {
        let mut names: Vec<String> = archive
            .list(dir)
            .unwrap()
            .map(|item| {
                if item.is_dir {
                    format!("{}/", item.name())
                } else {
                    item.name().to_string()
                }
            })
            .collect();
        names.sort();
        names
    }

    fn extract_all(archive: &Archive, inner: &str, dest: &Path) -> Vec<Result<()>> {
        archive
            .extract(
                &[(inner.to_string(), dest.to_path_buf())],
                Monitor::default(),
            )
            .unwrap()
    }

    #[test]
    fn formats_go_by_extension() {
        assert_eq!(format_of("a.ZIP"), Some(Format::Zip));
        assert_eq!(format_of("a.tar"), Some(Format::Tar));
        assert_eq!(format_of("a.Tar.Gz"), Some(Format::TarGz));
        assert_eq!(format_of("a.tgz"), Some(Format::TarGz));
        assert_eq!(format_of("a.TAR.XZ"), Some(Format::TarXz));
        assert_eq!(format_of("a.txz"), Some(Format::TarXz));
        assert_eq!(format_of("a.xz"), None);
        assert_eq!(format_of("a.gz"), None);
        assert_eq!(format_of(".zip"), None);
        assert_eq!(extract_dir_name("foo.tar.gz"), "foo");
        assert_eq!(extract_dir_name("Foo.ZIP"), "Foo");
        assert_eq!(extract_dir_name("x.tgz"), "x");
        assert_eq!(extract_dir_name("linux-6.1.tar.xz"), "linux-6.1");
        assert_eq!(extract_dir_name("x.txz"), "x");
        assert!(!Format::PACKABLE.contains(&Format::TarXz), "opened only");
        assert!(!Format::PACKABLE.contains(&Format::Tar), "opened only");
    }

    #[test]
    fn unsafe_names_are_refused() {
        assert_eq!(
            safe_components("./a//b/", false),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        for bad in ["/etc/passwd", "../x", "a/../../x", "a/..", "", "./", "a\0b"] {
            assert_eq!(safe_components(bad, false), None, "{bad:?}");
        }
        assert_eq!(safe_components("..\\x", true), None);
        assert_eq!(safe_components("\\x", true), None);
        #[cfg(windows)]
        assert_eq!(safe_components("C:/x", false), None);
    }

    #[test]
    fn a_zip_is_listed_with_implied_directories() {
        let dir = test_dir("pc_test_archive_zip_list");
        let path = dir.join("a.zip");
        zip_with(
            &path,
            &[
                ("top.txt", b"top"),
                ("empty/", b""),
                ("sub/deep/file.txt", b"hello"),
            ],
        );
        let archive = open(&path).unwrap();
        assert_eq!(names(&archive, ""), ["empty/", "sub/", "top.txt"]);
        assert_eq!(names(&archive, "sub"), ["deep/"]);
        assert_eq!(names(&archive, "sub/deep"), ["file.txt"]);
        assert!(archive.list("nope").is_none());
        let file = archive.list("sub/deep").unwrap().next().unwrap();
        assert_eq!(file.size, 5);
        assert!(file.modified.is_some());
        assert_eq!(
            archive.read_prefix("sub/deep/file.txt", 3, None).unwrap(),
            b"hel"
        );
        assert_eq!(archive.tree_size("").bytes, 8);
        assert!(Arc::ptr_eq(&archive, &open(&path).unwrap()), "cached");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_tar_gz_or_xz_with_dot_slash_names_is_listed_and_extracted() {
        let dir = test_dir("pc_test_archive_tgz");
        for (name, format) in [("a.tar.gz", Format::TarGz), ("a.tar.xz", Format::TarXz)] {
            let path = dir.join(name);
            let out = dir.join(format!("{name}.out"));
            tar_as(
                &path,
                format,
                &[
                    ("./", tar::EntryType::Directory, b""),
                    ("./src/", tar::EntryType::Directory, b""),
                    ("./src/main.rs", tar::EntryType::Regular, b"fn main() {}"),
                    ("README", tar::EntryType::Regular, b"old"),
                    ("./README", tar::EntryType::Regular, b"read me"),
                ],
            );
            let archive = open(&path).unwrap();
            assert_eq!(names(&archive, ""), ["README", "src/"]);
            // The top `./` is no entry left out; of two READMEs the last counts.
            assert_eq!(archive.skipped, 0);
            let modified = archive.list("src").unwrap().next().unwrap().modified;
            assert_eq!(modified, tar_time(1_700_000_000));
            assert_eq!(
                archive.read_prefix("README", 100, None).unwrap(),
                b"read me"
            );

            fs::create_dir(&out).unwrap();
            let results = archive
                .extract(
                    &[
                        ("src".to_string(), out.join("code")),
                        ("README".to_string(), out.join("README")),
                    ],
                    Monitor::default(),
                )
                .unwrap();
            assert!(results.iter().all(Result::is_ok), "{results:?}");
            assert_eq!(
                fs::read_to_string(out.join("code/main.rs")).unwrap(),
                "fn main() {}"
            );
            assert_eq!(fs::read_to_string(out.join("README")).unwrap(), "read me");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn traversal_absolute_and_link_entries_are_left_out() {
        let dir = test_dir("pc_test_archive_evil");
        let path = dir.join("evil.tar");
        tar_with(
            &path,
            false,
            &[
                ("../escaped.txt", tar::EntryType::Regular, b"x"),
                ("/abs.txt", tar::EntryType::Regular, b"x"),
                ("ok/../../up.txt", tar::EntryType::Regular, b"x"),
                ("link", tar::EntryType::Symlink, b""),
                ("link/passwd", tar::EntryType::Regular, b"inside"),
                ("fine.txt", tar::EntryType::Regular, b"fine"),
            ],
        );
        let archive = open(&path).unwrap();
        assert_eq!(archive.skipped, 4);
        assert_eq!(names(&archive, ""), ["fine.txt", "link/"]);

        let out = dir.join("out");
        let results = extract_all(&archive, "", &out);
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        assert!(!dir.join("escaped.txt").exists());
        assert!(!dir.join("up.txt").exists());
        assert!(!Path::new("/abs.txt").exists());
        // The symlink was never made, so the file under it is a plain one.
        let link = fs::symlink_metadata(out.join("link")).unwrap();
        assert!(link.is_dir() && !link.file_type().is_symlink());
        assert_eq!(
            fs::read_to_string(out.join("link/passwd")).unwrap(),
            "inside"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_zip_slip_name_is_left_out() {
        let dir = test_dir("pc_test_archive_zip_slip");
        let path = dir.join("slip.zip");
        zip_with(
            &path,
            &[
                ("../slipped.txt", b"x"),
                ("..\\win.txt", b"x"),
                ("ok.txt", b"ok"),
            ],
        );
        let archive = open(&path).unwrap();
        assert_eq!(archive.skipped, 2);
        let out = dir.join("out");
        let results = extract_all(&archive, "", &out);
        assert!(results.iter().all(Result::is_ok));
        assert!(!dir.join("slipped.txt").exists() && !dir.join("win.txt").exists());
        assert_eq!(fs::read_to_string(out.join("ok.txt")).unwrap(), "ok");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_already_in_the_destination_is_not_followed() {
        let dir = test_dir("pc_test_archive_dest_link");
        let path = dir.join("a.zip");
        zip_with(&path, &[("sub/f.txt", b"new"), ("g.txt", b"new")]);
        let elsewhere = dir.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("g.txt"), "old").unwrap();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        std::os::unix::fs::symlink(&elsewhere, out.join("sub")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("g.txt"), out.join("g.txt")).unwrap();

        let archive = open(&path).unwrap();
        let results = extract_all(&archive, "", &out);
        // Through the directory link: refused. Onto the file link: the
        // link is replaced, its target left alone.
        assert!(results[0].is_err());
        assert!(!elsewhere.join("f.txt").exists());
        assert_eq!(fs::read_to_string(elsewhere.join("g.txt")).unwrap(), "old");
        let results = extract_all(&archive, "g.txt", &out.join("g.txt"));
        assert!(results[0].is_ok());
        assert_eq!(fs::read_to_string(out.join("g.txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(elsewhere.join("g.txt")).unwrap(), "old");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelling_stops_and_leaves_no_half_file() {
        let dir = test_dir("pc_test_archive_cancel");
        let path = dir.join("a.tar");
        let big = vec![b'x'; 3 * CHUNK as usize];
        tar_with(&path, false, &[("big.bin", tar::EntryType::Regular, &big)]);
        let archive = open(&path).unwrap();
        let cancel = AtomicBool::new(false);
        // Cancel once the first chunk is written.
        let on_progress =
            |_: &Path, _: u64| cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let monitor = Monitor {
            cancel: Some(&cancel),
            on_progress: Some(&on_progress),
            on_file_done: None,
        };
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let result = archive.extract(&[(String::new(), out.clone())], monitor);
        assert!(result.is_err_and(|err| err.is::<crate::fs_ops::Cancelled>()));
        assert!(!out.join("big.bin").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_archive_is_indexed_again() {
        let dir = test_dir("pc_test_archive_changed");
        let path = dir.join("a.zip");
        zip_with(&path, &[("one.txt", b"1")]);
        let first = open(&path).unwrap();
        zip_with(&path, &[("one.txt", b"1"), ("two.txt", b"22")]);
        // A size change is enough even within one second.
        assert!(!first.is_current());
        assert_eq!(names(&open(&path).unwrap(), ""), ["one.txt", "two.txt"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A tar.xz as the real `xz` makes one (XZ Utils 5.8), in three blocks
    /// with a SHA-256 check: `tar --format=ustar -cf - sub | xz -9e
    /// --check=sha256 --block-size=4KiB`, `sub/hello.txt` holding
    /// `hi from xz\n`.
    const SYSTEM_TAR_XZ: &[u8] = &[
        0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x0a, 0xe1, 0xfb, 0x0c, 0xa1, 0x03, 0xc0, 0x7f,
        0x80, 0x20, 0x21, 0x01, 0x1c, 0x00, 0x00, 0x00, 0x00, 0xed, 0x1f, 0x05, 0x32, 0xe0, 0x0f,
        0xff, 0x00, 0x77, 0x5d, 0x00, 0x39, 0x9d, 0x48, 0x64, 0x11, 0xe4, 0x94, 0xb3, 0x4a, 0xc8,
        0xbc, 0xd1, 0xfe, 0x42, 0x4b, 0x63, 0x33, 0xd4, 0x1d, 0x8b, 0xdf, 0x5d, 0x38, 0x8f, 0xf2,
        0x50, 0x0b, 0x5b, 0x7e, 0xab, 0xcd, 0x5c, 0x9e, 0x28, 0x72, 0xa8, 0xae, 0xa5, 0x9e, 0x26,
        0x4c, 0xd5, 0xef, 0xce, 0x55, 0xe2, 0x75, 0xd6, 0xec, 0xf1, 0xb1, 0x20, 0xa3, 0x7c, 0x9c,
        0x22, 0x0e, 0xf0, 0x5d, 0x11, 0xfd, 0xec, 0xe2, 0x03, 0x2b, 0x89, 0x2c, 0x17, 0x10, 0x64,
        0x59, 0x49, 0xb2, 0xa5, 0x8c, 0x97, 0xb6, 0x75, 0x46, 0xf3, 0x1d, 0x7b, 0xbc, 0xdb, 0x1b,
        0x59, 0xf7, 0xf7, 0x96, 0xa5, 0xa5, 0x5d, 0x8a, 0xbd, 0x44, 0x7a, 0x3f, 0xab, 0xcf, 0xf9,
        0x34, 0xd0, 0x15, 0x02, 0x28, 0x8a, 0xae, 0xe5, 0xc5, 0xb1, 0x82, 0x78, 0x0e, 0x4d, 0x5a,
        0xab, 0xc5, 0x10, 0x00, 0x00, 0x00, 0x59, 0xe8, 0xce, 0xb5, 0xbd, 0x9f, 0x66, 0x1b, 0x31,
        0xf1, 0x8e, 0x43, 0x25, 0xff, 0x89, 0xad, 0x3b, 0xad, 0xe1, 0x63, 0x64, 0x20, 0x20, 0x5b,
        0xbb, 0xed, 0xbe, 0x57, 0xf6, 0x1d, 0xe4, 0xa7, 0x03, 0xc0, 0x21, 0x80, 0x20, 0x21, 0x01,
        0x1c, 0x00, 0x00, 0x00, 0x00, 0x16, 0xa9, 0xd8, 0x95, 0xe0, 0x0f, 0xff, 0x00, 0x19, 0x5d,
        0x00, 0x00, 0x6f, 0xfd, 0xff, 0xff, 0xa3, 0xb7, 0xff, 0x47, 0x3e, 0x48, 0x15, 0x72, 0x39,
        0x61, 0x51, 0xb8, 0x92, 0x28, 0xe6, 0xa3, 0x84, 0x9e, 0x29, 0x46, 0x00, 0x00, 0x00, 0x00,
        0xad, 0x7f, 0xac, 0xb2, 0x58, 0x6f, 0xc6, 0xe9, 0x66, 0xc0, 0x04, 0xd7, 0xd1, 0xd1, 0x6b,
        0x02, 0x4f, 0x58, 0x05, 0xff, 0x7c, 0xb4, 0x7c, 0x7a, 0x85, 0xda, 0xbd, 0x8b, 0x48, 0x89,
        0x2c, 0xa7, 0x03, 0xc0, 0x19, 0x80, 0x10, 0x21, 0x01, 0x1c, 0x00, 0x00, 0x00, 0x00, 0xa7,
        0x38, 0x31, 0x6b, 0xe0, 0x07, 0xff, 0x00, 0x11, 0x5d, 0x00, 0x00, 0x6f, 0xfd, 0xff, 0xff,
        0xa3, 0xb7, 0xff, 0x47, 0x3e, 0x48, 0x15, 0x70, 0x94, 0xa9, 0x60, 0x00, 0x00, 0x00, 0x00,
        0x00, 0xe5, 0xa0, 0x0a, 0xa9, 0x99, 0x1a, 0xc8, 0xa5, 0xee, 0x31, 0x09, 0x84, 0x4d, 0x84,
        0xa5, 0x55, 0x83, 0xbd, 0x20, 0x57, 0x2a, 0xd3, 0xff, 0xcd, 0x42, 0x79, 0x2f, 0x3c, 0x36,
        0xb1, 0x83, 0xad, 0x00, 0x03, 0xaf, 0x01, 0x80, 0x20, 0x51, 0x80, 0x20, 0x49, 0x80, 0x10,
        0xa9, 0xa3, 0xe0, 0xbe, 0x13, 0x3a, 0x83, 0xd7, 0x03, 0x00, 0x00, 0x00, 0x00, 0x0a, 0x59,
        0x5a,
    ];

    /// What `xz -9e` makes decompresses within the memory limit.
    #[test]
    fn a_single_xz_from_the_xz_tool_at_its_highest_preset_is_decompressed() {
        let dir = test_dir("pc_test_single_system_xz");
        let path = dir.join("hello.tar.bin.xz");
        fs::write(&path, SYSTEM_TAR_XZ).unwrap();
        let buf = read_decompressed_prefix(&path, Compressed::Xz, 1024 * 1024).unwrap();
        assert!(buf.starts_with(b"sub/"));
        assert_eq!(buf.len() % 512, 0, "a whole tar");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_tar_xz_from_the_xz_tool_is_listed_read_and_extracted() {
        let dir = test_dir("pc_test_archive_system_txz");
        let path = dir.join("hello.txz");
        fs::write(&path, SYSTEM_TAR_XZ).unwrap();
        let archive = open(&path).unwrap();
        assert_eq!(archive.format, Format::TarXz);
        assert_eq!(names(&archive, ""), ["sub/"]);
        assert_eq!(names(&archive, "sub"), ["hello.txt"]);
        assert_eq!(
            archive.read_prefix("sub/hello.txt", 100, None).unwrap(),
            b"hi from xz\n"
        );
        let out = dir.join("out");
        let results = extract_all(&archive, "", &out);
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        assert_eq!(
            fs::read(out.join("sub/hello.txt")).unwrap(),
            b"hi from xz\n"
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    /// A tar as GNU tar writes one, padded with zeros to a whole 10 KiB
    /// record, gzipped: `sub/hello.txt` holding `hi from gz\n`.
    fn padded_tar_gz() -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let data = b"hi from gz\n";
        let header = raw_header("sub/hello.txt", tar::EntryType::Regular, data.len() as u64);
        tar.append(&header, &data[..]).unwrap();
        let mut raw = tar.into_inner().unwrap();
        raw.resize(raw.len().next_multiple_of(10240), 0);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gz.write_all(&raw).unwrap();
        gz.finish().unwrap()
    }

    /// A tar.gz or tar.xz cut short anywhere — inside the entries, in the
    /// zero padding after tar's end marker (the xz tool's second and third
    /// blocks), or just the trailer with the checksum — is an error, not a
    /// listing passed off as whole; the archive whole still opens.
    #[test]
    fn a_tar_gz_or_xz_cut_short_anywhere_does_not_open() {
        let dir = test_dir("pc_test_archive_cut_short");
        for (name, whole) in [
            ("a.tar.xz", SYSTEM_TAR_XZ.to_vec()),
            ("a.tar.gz", padded_tar_gz()),
        ] {
            let path = dir.join(name);
            fs::write(&path, &whole).unwrap();
            let archive = index(&path, None).unwrap();
            assert_eq!(names(&archive, "sub"), ["hello.txt"], "{name}");
            for len in 1..whole.len() {
                fs::write(&path, &whole[..len]).unwrap();
                assert!(index(&path, None).is_err(), "{name} cut to {len} bytes");
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Extracting with an index made before the tail was cut off: the
    /// entries are all still there, but the files written from them aren't
    /// passed off as checked.
    #[test]
    fn extracting_from_an_archive_cut_short_since_its_index_says_so() {
        let dir = test_dir("pc_test_archive_cut_since");
        let gz = padded_tar_gz();
        let xz = SYSTEM_TAR_XZ;
        // 20 bytes off a gzip's end; an xz cut in its second block, all
        // zero padding.
        for (name, whole, cut) in [
            ("a.tar.gz", &gz[..], gz.len() - 20),
            ("a.tar.xz", xz, xz.len() / 2),
        ] {
            let path = dir.join(name);
            fs::write(&path, whole).unwrap();
            let archive = index(&path, None).unwrap();
            let out = dir.join("out");
            let results = extract_all(&archive, "sub/hello.txt", &out.join("hello.txt"));
            assert!(results[0].is_ok(), "{name}: {results:?}");

            fs::write(&path, &whole[..cut]).unwrap();
            assert!(!archive.is_current());
            for (inner, dest) in [("", "all"), ("sub/hello.txt", "hello.txt")] {
                let results = extract_all(&archive, inner, &out.join("again").join(dest));
                assert!(
                    results[0]
                        .as_ref()
                        .is_err_and(|err| err.to_string() == DAMAGED),
                    "{name} {inner:?}: {results:?}"
                );
            }
            fs::remove_dir_all(&out).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// An index used against the archive rewritten since — its entries in
    /// another order, the same sizes, maybe the same modification time —
    /// fails to read or extract instead of handing over another entry.
    #[test]
    fn an_old_index_never_reads_another_entry_of_the_changed_archive() {
        let dir = test_dir("pc_test_archive_old_index");
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let regular = tar::EntryType::Regular;
        for (name, format) in [
            ("a.tar", Format::Tar),
            ("a.tar.gz", Format::TarGz),
            ("a.tar.xz", Format::TarXz),
            ("a.zip", Format::Zip),
        ] {
            let path = dir.join(name);
            let write = |files: &[(&str, &[u8])]| match format {
                Format::Zip => zip_with(&path, files),
                _ => {
                    let entries: Vec<_> = files.iter().map(|(n, d)| (*n, regular, *d)).collect();
                    tar_as(&path, format, &entries);
                }
            };
            write(&[("a.txt", b"AAA"), ("b.txt", b"BBB")]);
            let old = index(&path, None).unwrap();
            write(&[("b.txt", b"BBB"), ("a.txt", b"AAA")]);
            let read = old.read_prefix("a.txt", 100, None);
            assert!(
                read.is_err_and(|err| err.to_string().contains("changed")),
                "{name}"
            );
            let results = extract_all(&old, "a.txt", &out.join("a.txt"));
            assert!(results[0].is_err(), "{name}");
            assert!(!out.join("a.txt").exists(), "{name}");

            // Shorter than it was: what's gone from it isn't extracted
            // as if it had been.
            write(&[("a.txt", b"AAA")]);
            assert!(old.read_prefix("b.txt", 100, None).is_err(), "{name}");
            let results = extract_all(&old, "", &out);
            assert!(results[0].is_err(), "{name}");
            assert!(!out.join("b.txt").exists(), "{name}");
            let _ = fs::remove_file(out.join("a.txt"));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn indexing_and_reading_stop_when_cancelled_even_inside_one_big_entry() {
        let dir = test_dir("pc_test_archive_cancel_index");
        let big = vec![b'x'; 4 * 1024 * 1024];
        let cancel = AtomicBool::new(false);
        for (name, format) in [
            ("a.tar.gz", Format::TarGz),
            ("a.tar.xz", Format::TarXz),
            ("a.tar", Format::Tar),
        ] {
            let path = dir.join(name);
            tar_as(
                &path,
                format,
                &[
                    ("big.bin", tar::EntryType::Regular, &big),
                    ("last.txt", tar::EntryType::Regular, b"last"),
                ],
            );
            cancel.store(true, Ordering::Relaxed);
            let indexed = index(&path, Some(&cancel));
            assert!(indexed.is_err_and(|err| err.is::<crate::fs_ops::Cancelled>()));
            assert!(cached(&path).is_none(), "{name}: nothing cached");

            cancel.store(false, Ordering::Relaxed);
            let archive = index(&path, Some(&cancel)).unwrap();
            assert!(Arc::ptr_eq(&archive, &cached(&path).unwrap()));
            cancel.store(true, Ordering::Relaxed);
            let read = archive.read_prefix("last.txt", 10, Some(&cancel));
            assert!(read.is_err_and(|err| err.is::<crate::fs_ops::Cancelled>()));
            cancel.store(false, Ordering::Relaxed);
            assert_eq!(
                archive.read_prefix("last.txt", 10, Some(&cancel)).unwrap(),
                b"last"
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dropping_background_work_cancels_it() {
        let (started, wait_started) = mpsc::channel();
        let (seen, saw_cancel) = mpsc::channel();
        let work = Background::spawn(move |cancel: &AtomicBool| {
            started.send(()).unwrap();
            while !cancel.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(1));
            }
            seen.send(()).unwrap();
            Ok(())
        });
        wait_started.recv().unwrap();
        assert!(work.try_take().is_none(), "still working");
        drop(work);
        saw_cancel.recv_timeout(Duration::from_secs(5)).unwrap();

        let done = Background::spawn(|_: &AtomicBool| Ok(7));
        assert_eq!(done.wait(Duration::from_secs(5)).unwrap().unwrap(), 7);
    }

    pub(crate) fn gz_of(data: &[u8]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(data).unwrap();
        gz.finish().unwrap()
    }

    pub(crate) fn xz_of(data: &[u8]) -> Vec<u8> {
        let mut xz =
            lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
        xz.write_all(data).unwrap();
        xz.finish().unwrap()
    }

    #[test]
    fn single_compressed_files_are_told_by_name() {
        assert_eq!(
            compressed_of("data.json.xz"),
            Some((Compressed::Xz, "data.json"))
        );
        assert_eq!(
            compressed_of("Notes.TXT.GZ"),
            Some((Compressed::Gz, "Notes.TXT"))
        );
        assert_eq!(compressed_of("x.gz"), Some((Compressed::Gz, "x")));
        for archive_or_not in [
            "a.tar.gz", "a.tgz", "a.TAR.XZ", "a.txz", "a.zip", ".gz", "gz", "a.txt",
        ] {
            assert_eq!(compressed_of(archive_or_not), None, "{archive_or_not}");
        }
    }

    #[test]
    fn a_single_gz_or_xz_is_decompressed_concatenated_streams_too() {
        let dir = test_dir("pc_test_single_compressed");
        for (kind, compress) in [
            (Compressed::Gz, gz_of as fn(&[u8]) -> Vec<u8>),
            (Compressed::Xz, xz_of),
        ] {
            let path = dir.join("f");
            fs::write(&path, compress(b"{\"a\": 1}\n")).unwrap();
            assert_eq!(
                read_decompressed_prefix(&path, kind, 100).unwrap(),
                b"{\"a\": 1}\n"
            );
            // Two members/streams one after the other read as one file.
            let mut two = compress(b"first\n");
            two.extend(compress(b"second\n"));
            fs::write(&path, &two).unwrap();
            assert_eq!(
                read_decompressed_prefix(&path, kind, 100).unwrap(),
                b"first\nsecond\n",
                "{kind:?}"
            );
            // An empty file compressed is empty, not an error.
            fs::write(&path, compress(b"")).unwrap();
            assert!(
                read_decompressed_prefix(&path, kind, 100)
                    .unwrap()
                    .is_empty()
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// However much it would unpack to (a decompression bomb), no more
    /// than the limit is decompressed.
    #[test]
    fn a_single_gz_or_xz_is_decompressed_only_up_to_the_limit() {
        let dir = test_dir("pc_test_single_compressed_limit");
        let big = vec![b'z'; 3 * 1024 * 1024];
        for (kind, compress) in [
            (Compressed::Gz, gz_of as fn(&[u8]) -> Vec<u8>),
            (Compressed::Xz, xz_of),
        ] {
            let path = dir.join("f");
            let packed = compress(&big);
            assert!(packed.len() < 64 * 1024, "{kind:?}: {}", packed.len());
            fs::write(&path, &packed).unwrap();
            let buf = read_decompressed_prefix(&path, kind, 1024 * 1024).unwrap();
            assert_eq!(buf.len(), 1024 * 1024, "{kind:?}");
            assert!(buf.iter().all(|&b| b == b'z'));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Cut short anywhere — in the data or just the trailer with its
    /// checksum — or not compressed at all: an error, not part passed off
    /// as the whole.
    #[test]
    fn a_single_gz_or_xz_cut_short_or_corrupt_is_an_error() {
        let dir = test_dir("pc_test_single_compressed_cut");
        let text: Vec<u8> = (0..20_000u32)
            .flat_map(|n| format!("line {n}\n").into_bytes())
            .collect();
        for (kind, compress) in [
            (Compressed::Gz, gz_of as fn(&[u8]) -> Vec<u8>),
            (Compressed::Xz, xz_of),
        ] {
            let path = dir.join("f");
            let whole = compress(&text);
            for cut in [whole.len() / 2, whole.len() - 4, whole.len() - 1] {
                fs::write(&path, &whole[..cut]).unwrap();
                let err = read_decompressed_prefix(&path, kind, 1024 * 1024)
                    .expect_err(&format!("{kind:?} cut at {cut}"));
                assert!(
                    format!("{err:#}").contains("damaged or cut short"),
                    "{err:#}"
                );
            }
            // A flipped bit in the data fails its checksum.
            let mut flipped = whole.clone();
            let at = flipped.len() / 2;
            flipped[at] ^= 0x10;
            fs::write(&path, &flipped).unwrap();
            assert!(
                read_decompressed_prefix(&path, kind, 1024 * 1024).is_err(),
                "{kind:?}"
            );
            fs::write(&path, b"plain text, not compressed\n").unwrap();
            assert!(
                read_decompressed_prefix(&path, kind, 100).is_err(),
                "{kind:?}"
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    type Compress = fn(&[u8]) -> Vec<u8>;

    fn compressors() -> [(Compressed, Compress); 2] {
        [(Compressed::Gz, gz_of), (Compressed::Xz, xz_of)]
    }

    /// What's in `dir` besides `keep`: nothing, after a decompress that
    /// failed or was cancelled.
    fn others_in(dir: &Path, keep: &[&str]) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| !keep.contains(&name.as_str()))
            .collect()
    }

    #[test]
    fn a_single_gz_or_xz_is_decompressed_to_a_file_with_its_modified_time() {
        let dir = test_dir("pc_test_decompress_file");
        let text: Vec<u8> = (0..50_000u32)
            .flat_map(|n| format!("line {n}\n").into_bytes())
            .collect();
        for (kind, compress) in compressors() {
            let src = dir.join("data.json.z");
            let mut two = compress(&text);
            two.extend(compress(b"second\n"));
            fs::write(&src, &two).unwrap();
            let when = SystemTime::now() - Duration::from_secs(5 * 24 * 3600);
            File::options()
                .write(true)
                .open(&src)
                .unwrap()
                .set_modified(when)
                .unwrap();
            let reported = AtomicU64::new(0);
            let on_progress = |_: &Path, bytes: u64| {
                reported.fetch_add(bytes, Ordering::Relaxed);
            };
            let monitor = Monitor {
                on_progress: Some(&on_progress),
                ..Monitor::default()
            };
            // Into a directory not there yet, as Copy makes it.
            let target = dir.join("out/data.json");
            decompress_file(&src, kind, &target, monitor).unwrap();
            let mut expected = text.clone();
            expected.extend(b"second\n");
            assert_eq!(fs::read(&target).unwrap(), expected, "{kind:?}");
            assert_eq!(
                fs::metadata(&target).unwrap().modified().unwrap(),
                fs::metadata(&src).unwrap().modified().unwrap(),
                "{kind:?}"
            );
            assert_eq!(reported.load(Ordering::Relaxed), two.len() as u64);
            assert_eq!(fs::read(&src).unwrap(), two, "the source stays");
            // A file there is replaced.
            fs::write(&target, "old").unwrap();
            decompress_file(&src, kind, &target, Monitor::default()).unwrap();
            assert_eq!(fs::read(&target).unwrap(), expected, "{kind:?}");
            assert_eq!(
                others_in(&dir.join("out"), &["data.json"]),
                Vec::<String>::new()
            );
            fs::remove_dir_all(dir.join("out")).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_damaged_single_gz_or_xz_leaves_nothing_and_the_old_file_whole() {
        let dir = test_dir("pc_test_decompress_damaged");
        let text: Vec<u8> = (0..20_000u32)
            .flat_map(|n| format!("line {n}\n").into_bytes())
            .collect();
        for (kind, compress) in compressors() {
            let src = dir.join("f.z");
            let target = dir.join("f");
            fs::write(&target, "the old one").unwrap();
            let whole = compress(&text);
            for cut in [whole.len() / 2, whole.len() - 1] {
                fs::write(&src, &whole[..cut]).unwrap();
                let err = decompress_file(&src, kind, &target, Monitor::default())
                    .expect_err(&format!("{kind:?} cut at {cut}"));
                assert!(
                    format!("{err:#}").contains("damaged or cut short"),
                    "{err:#}"
                );
                assert_eq!(fs::read_to_string(&target).unwrap(), "the old one");
                assert_eq!(others_in(&dir, &["f.z", "f"]), Vec::<String>::new());
            }
        }
        // A directory in the way isn't written into.
        fs::remove_file(dir.join("f")).unwrap();
        fs::create_dir(dir.join("f")).unwrap();
        fs::write(dir.join("f.z"), gz_of(b"x")).unwrap();
        let err = decompress_file(
            &dir.join("f.z"),
            Compressed::Gz,
            &dir.join("f"),
            Monitor::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("is a directory"), "{err}");
        assert_eq!(others_in(&dir, &["f.z", "f"]), Vec::<String>::new());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelling_a_decompress_leaves_nothing_and_the_old_file_whole() {
        let dir = test_dir("pc_test_decompress_cancel");
        let big = vec![b'x'; 4 * 1024 * 1024];
        for (kind, compress) in compressors() {
            let src = dir.join("big.z");
            let target = dir.join("big");
            fs::write(&src, compress(&big)).unwrap();
            fs::write(&target, "the old one").unwrap();
            let cancel = AtomicBool::new(false);
            // Cancelled once the first bytes are read.
            let on_progress = |_: &Path, _: u64| cancel.store(true, Ordering::Relaxed);
            let monitor = Monitor {
                cancel: Some(&cancel),
                on_progress: Some(&on_progress),
                on_file_done: None,
            };
            let result = decompress_file(&src, kind, &target, monitor);
            assert!(
                result.is_err_and(|err| err.is::<crate::fs_ops::Cancelled>()),
                "{kind:?}"
            );
            assert_eq!(fs::read_to_string(&target).unwrap(), "the old one");
            assert_eq!(others_in(&dir, &["big.z", "big"]), Vec::<String>::new());
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
