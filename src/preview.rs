use std::cell::RefCell;
use std::fs;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::archive::{Archive, Background};
use crate::editor::{self, LineLayout};
use crate::pane::Pane;

/// How much of a file's start is read for the quick-view preview and to
/// sniff whether it's text or binary. Loaded once per selection and kept in
/// memory; scrolling moves within this buffer rather than reading more.
pub const PREVIEW_READ_LIMIT: usize = 1024 * 1024;

/// Formats PC can decode itself (the `image` crate features enabled in
/// Cargo.toml).
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp"];

pub fn is_image(name: &str) -> bool {
    crate::app::has_extension(name, IMAGE_EXTENSIONS)
}

/// A directory entry as shown in the quick-view listing: just enough to
/// render a name and color it, no size/modified columns.
pub struct DirEntryPreview {
    pub name: String,
    pub is_dir: bool,
}

/// What the quick-view preview pane has to show for the currently selected
/// entry in the source pane.
pub enum PreviewContent {
    /// Nothing selected (e.g. an empty directory).
    Empty,
    Directory(Vec<DirEntryPreview>),
    /// Sniffed as binary (contains a NUL byte in the sampled prefix) — shown
    /// as just a size, never dumped as text.
    Binary(u64),
    /// Shared with the cache (see `read_file`), so showing it again costs
    /// nothing.
    Text(Rc<Vec<String>>),
    Error(String),
    /// A file in an archive still being read, off the UI thread (see
    /// `read_archive_file`).
    Loading,
}

impl PreviewContent {
    /// The same content (text shared, not copied), for what the cache keeps.
    fn shallow_clone_if_cacheable(&self) -> Option<Self> {
        match self {
            PreviewContent::Text(lines) => Some(PreviewContent::Text(Rc::clone(lines))),
            PreviewContent::Binary(size) => Some(PreviewContent::Binary(*size)),
            _ => None,
        }
    }

    fn shallow_clone(&self) -> Self {
        self.shallow_clone_if_cacheable()
            .unwrap_or(PreviewContent::Empty)
    }

    pub fn line_count(&self) -> usize {
        match self {
            PreviewContent::Text(lines) => lines.len(),
            PreviewContent::Directory(entries) => entries.len(),
            _ => 0,
        }
    }

    /// How many screen rows the content takes in a preview `width` cells
    /// wide: for `Text` with `wrap` (the editor's Wrap Lines, shared), a
    /// long line spans several, broken exactly where the editor breaks it.
    /// Scroll clamping (so the last line lands at the bottom instead of
    /// getting cut off) needs this, not the count of lines.
    pub fn screen_row_count(&self, width: usize, wrap: bool) -> usize {
        match self {
            PreviewContent::Text(lines) if wrap => {
                lines.iter().map(|line| rows_of(line, width).len()).sum()
            }
            _ => self.line_count(),
        }
    }

    /// The screen row at which text line `line` starts, in the same terms.
    pub fn first_row_of(&self, line: usize, width: usize, wrap: bool) -> usize {
        match self {
            PreviewContent::Text(lines) if wrap => lines
                .iter()
                .take(line)
                .map(|line| rows_of(line, width).len())
                .sum(),
            _ => line,
        }
    }

    /// The text line screen row `row` belongs to (the inverse of
    /// `first_row_of`), for keeping the same place when wrapping is
    /// switched.
    pub fn line_at_row(&self, row: usize, width: usize, wrap: bool) -> usize {
        match self {
            PreviewContent::Text(lines) if wrap => {
                let mut seen = 0;
                for (idx, line) in lines.iter().enumerate() {
                    seen += rows_of(line, width).len();
                    if seen > row {
                        return idx;
                    }
                }
                lines.len()
            }
            _ => row,
        }
    }

    /// Cells the widest text line takes unwrapped: how far the preview can
    /// scroll sideways.
    pub fn widest_line(&self) -> usize {
        match self {
            PreviewContent::Text(lines) => lines
                .iter()
                .map(|line| {
                    let layout = LineLayout::new(line, None);
                    layout.x_of(0, layout.chars.len())
                })
                .max()
                .unwrap_or(0),
            _ => 0,
        }
    }
}

/// Where the rows of `line` start, wrapped for a preview `width` cells wide.
pub fn rows_of(line: &str, width: usize) -> Vec<usize> {
    LineLayout::new(line, Some(editor::wrap_width_for(width))).starts
}

pub fn build_preview(pane: &Pane) -> PreviewContent {
    let Some(entry) = pane.selected_entry() else {
        return PreviewContent::Empty;
    };

    // Inside an archive, from it — except ".." at its top, which is the
    // directory on disk it's in.
    if pane.in_archive() {
        let Some((archive, inner)) = pane.selected_inner() else {
            return match list_dir(pane.real_dir(), pane.hide_hidden) {
                Ok(entries) => PreviewContent::Directory(entries),
                Err(err) => PreviewContent::Error(err.to_string()),
            };
        };
        return if entry.is_dir {
            PreviewContent::Directory(list_archive_dir(archive, &inner, pane.hide_hidden))
        } else {
            read_archive_file(archive, &inner)
        };
    }

    let Some(path) = pane.preview_target() else {
        return PreviewContent::Empty;
    };
    if entry.is_dir {
        return match list_dir(&path, pane.hide_hidden) {
            Ok(entries) => PreviewContent::Directory(entries),
            Err(err) => PreviewContent::Error(err.to_string()),
        };
    }

    // Opening a named pipe blocks until something writes to it (and reading
    // a device can block or never end), which froze the whole UI; only
    // regular files get read.
    let meta = match fs::metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            return PreviewContent::Error(
                "Special file (pipe, socket or device): not previewed".to_string(),
            );
        }
        Ok(meta) => meta,
        Err(err) => return PreviewContent::Error(err.to_string()),
    };
    read_file(&path, &meta)
}

/// The file last read for the preview: which one, and as it was then.
type CachedFile = ((PathBuf, Option<SystemTime>, u64), PreviewContent);

thread_local! {
    /// The preview of the last file read, while it stays as it was: it's
    /// asked for on every redraw (and by find, scrolling and the F-key bar),
    /// and reading up to a megabyte each time for the same answer was a
    /// waste. A file that changes gets a new modification time or size,
    /// and is read again — which is how the quick view follows it.
    static LAST_FILE: RefCell<Option<CachedFile>> = const { RefCell::new(None) };
}

fn read_file(path: &Path, meta: &fs::Metadata) -> PreviewContent {
    let key = (path.to_path_buf(), meta.modified().ok(), meta.len());
    let cached = LAST_FILE.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|(at, _)| *at == key)
            .map(|(_, content)| content.shallow_clone())
    });
    if let Some(content) = cached {
        return content;
    }
    let content = read_file_now(path, meta.len());
    if let Some(copy) = content.shallow_clone_if_cacheable() {
        LAST_FILE.with(|cell| *cell.borrow_mut() = Some((key, copy)));
    }
    content
}

/// The file in an archive last previewed: which archive (held, so it can't
/// be another one at the same address), the path in it, and what it showed.
type CachedArchiveFile = ((Arc<Archive>, String), PreviewContent);

thread_local! {
    /// Like `LAST_FILE`, for a file in an archive — failures kept too: a
    /// gzipped tar is read from its start to get at a file, which isn't
    /// something to do again on every redraw. An archive that changes is
    /// indexed anew, so a new `Arc`, and read again.
    static LAST_ARCHIVE_FILE: RefCell<Option<CachedArchiveFile>> = const { RefCell::new(None) };
}

/// A file in an archive being read for the preview: which one, and the
/// thread reading it.
struct ArchiveRead {
    archive: Arc<Archive>,
    inner: String,
    reading: Background<Vec<u8>>,
}

impl ArchiveRead {
    fn is_of(&self, archive: &Arc<Archive>, inner: &str) -> bool {
        Arc::ptr_eq(&self.archive, archive) && self.inner == inner
    }
}

thread_local! {
    /// The read under way, if any: only ever the one the preview last
    /// asked for — another replaces it, which cancels it.
    static ARCHIVE_READ: RefCell<Option<ArchiveRead>> = const { RefCell::new(None) };
}

/// How long the preview waits for a file in an archive before it shows
/// "Reading…": one in a zip, or near the start of a tar, is there by then.
const READ_GRACE: Duration = Duration::from_millis(30);

/// Whether a file in an archive is being read for the preview: the main
/// loop then redraws more often, to show it as soon as it's there.
pub fn is_loading() -> bool {
    ARCHIVE_READ.with(|cell| cell.borrow().is_some())
}

/// Stops reading a file in an archive for the preview unless it's the one
/// at `target` (a pane's `preview_target`): the cursor has moved on, or
/// the quick view closed (`None`).
pub fn cancel_read_unless(target: Option<&Path>) {
    ARCHIVE_READ.with(|cell| {
        let mut slot = cell.borrow_mut();
        let wanted = slot.as_ref().is_some_and(|read| {
            target.is_some_and(|target| {
                crate::archive::join_path(&read.archive.path, &read.inner) == target
            })
        });
        if !wanted {
            *slot = None;
        }
    });
}

/// The start of the file at `inner` in `archive`, read on a thread of its
/// own — a file deep in a gzipped tar means reading through all before
/// it. `Loading` until it's there; asked for again (every redraw), it's
/// picked up and kept, as the last one read.
fn read_archive_file(archive: &Arc<Archive>, inner: &str) -> PreviewContent {
    let cached = LAST_ARCHIVE_FILE.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|((at, path), _)| Arc::ptr_eq(at, archive) && path == inner)
            .map(|(_, content)| match content {
                PreviewContent::Error(message) => PreviewContent::Error(message.clone()),
                other => other.shallow_clone(),
            })
    });
    if let Some(content) = cached {
        return content;
    }
    let result = ARCHIVE_READ.with(|cell| {
        let mut slot = cell.borrow_mut();
        let read = match slot.take() {
            Some(read) if read.is_of(archive, inner) => {
                let result = read.reading.try_take();
                if result.is_none() {
                    *slot = Some(read);
                }
                return result;
            }
            // Another file's: dropped, which cancels it.
            _ => {
                let (from, path) = (Arc::clone(archive), inner.to_string());
                ArchiveRead {
                    archive: Arc::clone(archive),
                    inner: inner.to_string(),
                    reading: Background::spawn(move |cancel| {
                        from.read_prefix(&path, PREVIEW_READ_LIMIT, Some(cancel))
                    }),
                }
            }
        };
        let result = read.reading.wait(READ_GRACE);
        if result.is_none() {
            *slot = Some(read);
        }
        result
    });
    let Some(result) = result else {
        return PreviewContent::Loading;
    };
    let size = archive
        .list(crate::archive::parent_of(inner))
        .and_then(|mut items| items.find(|item| item.path == inner))
        .map_or(0, |item| item.size);
    let content = match result {
        Ok(buf) => content_of(buf, size),
        Err(err) => PreviewContent::Error(format!("{err:#}")),
    };
    let copy = match &content {
        PreviewContent::Error(message) => PreviewContent::Error(message.clone()),
        other => other.shallow_clone(),
    };
    LAST_ARCHIVE_FILE
        .with(|cell| *cell.borrow_mut() = Some(((Arc::clone(archive), inner.to_string()), copy)));
    content
}

/// A directory in an archive, as `list_dir` lists one on disk.
fn list_archive_dir(archive: &Archive, inner: &str, hide_hidden: bool) -> Vec<DirEntryPreview> {
    let mut entries: Vec<DirEntryPreview> = archive
        .list(inner)
        .into_iter()
        .flatten()
        .filter(|item| !(hide_hidden && item.name().starts_with('.')))
        .map(|item| DirEntryPreview {
            name: item.name().to_string(),
            is_dir: item.is_dir,
        })
        .collect();
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    entries
}

fn read_file_now(path: &Path, size: u64) -> PreviewContent {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) => return PreviewContent::Error(err.to_string()),
    };
    let mut buf = vec![0u8; PREVIEW_READ_LIMIT];
    let read = match file.read(&mut buf) {
        Ok(n) => n,
        Err(err) => return PreviewContent::Error(err.to_string()),
    };
    buf.truncate(read);
    content_of(buf, size)
}

/// The start of a file, `size` bytes in all, as the preview shows it.
fn content_of(buf: Vec<u8>, size: u64) -> PreviewContent {
    if buf.contains(&0u8) {
        PreviewContent::Binary(size)
    } else {
        let text = String::from_utf8_lossy(&buf).into_owned();
        // An invisible byte order mark, dropped as the editor drops it, so
        // the text (and find's columns in it) are the same in both.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        PreviewContent::Text(Rc::new(text.lines().map(str::to_string).collect()))
    }
}

/// Lists `path`'s contents as names only (directories first, then files,
/// each alphabetical), mirroring `Pane::reload`'s ordering but without the
/// size/modified columns a full listing needs.
fn list_dir(path: &Path, hide_hidden: bool) -> std::io::Result<Vec<DirEntryPreview>> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in fs::read_dir(path)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        if hide_hidden && name.starts_with('.') {
            continue;
        }
        let is_dir = fs::metadata(entry.path())
            .or_else(|_| entry.metadata())
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if is_dir {
            dirs.push(name);
        } else {
            files.push(name);
        }
    }
    dirs.sort_by_key(|name| name.to_lowercase());
    files.sort_by_key(|name| name.to_lowercase());

    let mut entries: Vec<DirEntryPreview> = dirs
        .into_iter()
        .map(|name| DirEntryPreview { name, is_dir: true })
        .collect();
    entries.extend(files.into_iter().map(|name| DirEntryPreview {
        name,
        is_dir: false,
    }));
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_extensions() {
        assert!(is_image("a.JPG"));
        assert!(is_image("b.webp"));
        assert!(!is_image("c.svg"));
        assert!(!is_image("jpg"));
    }

    #[cfg(unix)]
    #[test]
    fn named_pipe_is_not_read_for_preview() {
        let base = std::env::temp_dir().join("pc_test_preview_fifo");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(base.join("pipe"))
            .status()
            .unwrap();
        assert!(made.success());

        let mut pane = Pane::new(base.clone(), false).unwrap();
        pane.selected = pane.entries.iter().position(|e| e.name == "pipe").unwrap();

        // Without the guard File::open blocks forever waiting for a writer.
        assert!(matches!(build_preview(&pane), PreviewContent::Error(_)));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn regular_file_is_still_previewed_as_text() {
        let base = std::env::temp_dir().join("pc_test_preview_text");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.txt"), "hello\nworld\n").unwrap();

        let mut pane = Pane::new(base.clone(), false).unwrap();
        pane.selected = pane.entries.iter().position(|e| e.name == "a.txt").unwrap();

        assert!(matches!(build_preview(&pane), PreviewContent::Text(lines) if lines[0] == "hello"));
        fs::remove_dir_all(&base).unwrap();
    }
}
