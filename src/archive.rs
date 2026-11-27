//! Archives as read-only directories: an index of what's inside a zip, tar
//! or tar.gz (built once per archive and kept while it stays the same), and
//! the two ways anything comes out of one — the start of a file for the
//! quick view, and extracting entries onto the disk.
//!
//! Nothing here ever writes into an archive. Entry names are checked once,
//! when indexed (and again as a tar stream is read for extraction): an
//! absolute path, a `..` or anything else that isn't a plain name is left
//! out, so no entry can land outside where it's extracted to. Symlinks and
//! hard links are left out too — nothing is extracted through one.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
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
    Tar,
    TarGz,
}

impl Format {
    /// The formats Pack makes, in the order its dialog offers them.
    pub const PACKABLE: [Format; 3] = [Format::Zip, Format::TarGz, Format::Tar];

    /// The format's name, as Pack's dialog shows it and remembers it.
    pub fn label(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::TarGz => "tar.gz",
            Format::Tar => "tar",
        }
    }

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
            Format::Tar => ".tar",
        }
    }
}

/// Name endings PC opens as archives, longest first so `.tar.gz` wins over
/// a plain `.gz`-less `.tar` check.
const SUFFIXES: &[(&str, Format)] = &[
    (".tar.gz", Format::TarGz),
    (".tgz", Format::TarGz),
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

/// A tar, gzipped or not, read from the start.
fn tar_stream<'a>(
    path: &Path,
    format: Format,
    cancel: Option<&'a AtomicBool>,
) -> io::Result<tar::Archive<Box<dyn Read + 'a>>> {
    let file = BufReader::new(CancelRead::new(File::open(path)?, cancel));
    let reader: Box<dyn Read + 'a> = if format == Format::TarGz {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    Ok(tar::Archive::new(reader))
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
            // A plain tar can skip over the data it doesn't need; a gzipped
            // one has to be read through.
            Format::Tar => {
                let mut tar = tar::Archive::new(CancelRead::new(File::open(path)?, cancel));
                builder.add_tar(tar.entries_with_seek()?)?;
            }
            Format::TarGz => builder.add_tar(tar_stream(path, format, cancel)?.entries()?)?,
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
            Format::TarGz => {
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
            Format::Tar | Format::TarGz => {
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
                for (at, entry) in tar.entries()?.enumerate() {
                    if wanted.is_empty() {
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
    use std::sync::atomic::AtomicBool;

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
        let file = File::create(path).unwrap();
        let writer: Box<dyn Write> = if gz {
            Box::new(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::fast(),
            ))
        } else {
            Box::new(file)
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
        assert_eq!(format_of("a.gz"), None);
        assert_eq!(format_of(".zip"), None);
        assert_eq!(extract_dir_name("foo.tar.gz"), "foo");
        assert_eq!(extract_dir_name("Foo.ZIP"), "Foo");
        assert_eq!(extract_dir_name("x.tgz"), "x");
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
    fn a_tar_gz_with_dot_slash_names_is_listed_and_extracted() {
        let dir = test_dir("pc_test_archive_tgz");
        let path = dir.join("a.tar.gz");
        tar_with(
            &path,
            true,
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

        let out = dir.join("out");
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

    /// An index used against the archive rewritten since — its entries in
    /// another order, the same sizes, maybe the same modification time —
    /// fails to read or extract instead of handing over another entry.
    #[test]
    fn an_old_index_never_reads_another_entry_of_the_changed_archive() {
        let dir = test_dir("pc_test_archive_old_index");
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let regular = tar::EntryType::Regular;
        for (name, gz) in [
            ("a.tar", Some(false)),
            ("a.tar.gz", Some(true)),
            ("a.zip", None),
        ] {
            let path = dir.join(name);
            let write = |files: &[(&str, &[u8])]| match gz {
                Some(gz) => {
                    let entries: Vec<_> = files.iter().map(|(n, d)| (*n, regular, *d)).collect();
                    tar_with(&path, gz, &entries);
                }
                None => zip_with(&path, files),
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
        for (name, gz) in [("a.tar.gz", true), ("a.tar", false)] {
            let path = dir.join(name);
            tar_with(
                &path,
                gz,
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
}
