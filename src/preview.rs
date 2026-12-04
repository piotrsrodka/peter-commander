use std::cell::RefCell;
use std::fs;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::archive::{self, Archive, Background, Compressed};
use crate::editor::{self, LineLayout};
use crate::git_diff::{self, DiffKind, DiffRequest, DiffText};
use crate::hex::{HexData, HexSource};
use crate::pane::Pane;
use crate::syntax::LineSpans;

/// How much of a file's start is read for the quick-view preview and to
/// sniff whether it's text or binary. Loaded once per selection and kept in
/// memory; scrolling moves within this buffer rather than reading more.
pub const PREVIEW_READ_LIMIT: usize = 1_000_000;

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

/// A text file as the quick view shows it: its lines, and what its status
/// line (on the bottom border) says of it, counted once when it's read.
#[derive(Debug)]
pub struct TextPreview {
    /// Shared on with syntax colouring and find, which know the text by it.
    pub lines: Arc<Vec<String>>,
    pub stats: TextStats,
    /// The text ends with a line break, which `lines` don't keep: a copy
    /// running to the end gets it back, as the editor's. Never for a cut
    /// text, whose end isn't the file's.
    pub ends_with_newline: bool,
}

impl std::ops::Deref for TextPreview {
    type Target = Vec<String>;

    fn deref(&self) -> &Vec<String> {
        &self.lines
    }
}

/// What's known of a previewed text: its lines and words (whitespace
/// separated, as `wc -w` counts them) in the part read, the whole size if
/// known, whether only its start was read (`cut`: the counts are then of
/// that start only), and its encoding if it was valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextStats {
    pub lines: usize,
    pub words: usize,
    pub size: Option<u64>,
    pub cut: bool,
    pub encoding: Option<&'static str>,
}

/// What the quick-view preview pane has to show for the currently selected
/// entry in the source pane.
pub enum PreviewContent {
    /// Nothing selected (e.g. an empty directory).
    Empty,
    Directory(Vec<DirEntryPreview>),
    /// Sniffed as binary (contains a NUL byte in the sampled prefix): the
    /// quick view shows it as hex (see `hex_source`), or — switched to text
    /// with F4 — as just a size, never dumped as text.
    Binary(u64),
    /// Shared with the cache (see `read_file`), so showing it again costs
    /// nothing.
    Text(Arc<TextPreview>),
    Error(String),
    /// A file in an archive still being read, off the UI thread (see
    /// `read_archive_file`), or a diff still coming (`read_diff`).
    Loading,
    /// A changed file's diff, coloured by its lines' classes; scrolled and
    /// wrapped as `Text` is.
    Diff(Rc<DiffText>),
}

impl PreviewContent {
    /// The same content (text shared, not copied), for what the cache keeps.
    fn shallow_clone_if_cacheable(&self) -> Option<Self> {
        match self {
            PreviewContent::Text(lines) => Some(PreviewContent::Text(Arc::clone(lines))),
            PreviewContent::Binary(size) => Some(PreviewContent::Binary(*size)),
            PreviewContent::Diff(diff) => Some(PreviewContent::Diff(Rc::clone(diff))),
            _ => None,
        }
    }

    /// The lines of text there are to lay out: a text file's, or a diff's.
    fn text_lines(&self) -> Option<&[String]> {
        match self {
            PreviewContent::Text(lines) => Some(lines),
            PreviewContent::Diff(diff) => Some(&diff.lines),
            _ => None,
        }
    }

    /// As `shallow_clone`, an error's message copied too.
    fn clone_with_errors(&self) -> Self {
        match self {
            PreviewContent::Error(message) => PreviewContent::Error(message.clone()),
            other => other.shallow_clone(),
        }
    }

    fn shallow_clone(&self) -> Self {
        self.shallow_clone_if_cacheable()
            .unwrap_or(PreviewContent::Empty)
    }

    pub fn line_count(&self) -> usize {
        match self {
            PreviewContent::Directory(entries) => entries.len(),
            other => other.text_lines().map_or(0, <[String]>::len),
        }
    }

    /// How many screen rows the content takes in a preview `width` cells
    /// wide: for `Text` with `wrap` (the editor's Wrap Lines, shared), a
    /// long line spans several, broken exactly where the editor breaks it.
    /// Scroll clamping (so the last line lands at the bottom instead of
    /// getting cut off) needs this, not the count of lines.
    pub fn screen_row_count(&self, width: usize, wrap: bool) -> usize {
        match self.text_lines() {
            Some(lines) if wrap => lines.iter().map(|line| rows_of(line, width).len()).sum(),
            _ => self.line_count(),
        }
    }

    /// The screen row at which text line `line` starts, in the same terms.
    pub fn first_row_of(&self, line: usize, width: usize, wrap: bool) -> usize {
        match self.text_lines() {
            Some(lines) if wrap => lines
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
        match self.text_lines() {
            Some(lines) if wrap => {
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
        self.text_lines()
            .into_iter()
            .flatten()
            .map(|line| {
                let layout = LineLayout::new(line, None);
                layout.x_of(0, layout.chars.len())
            })
            .max()
            .unwrap_or(0)
    }
}

/// Where the rows of `line` start, wrapped for a preview `width` cells wide.
pub fn rows_of(line: &str, width: usize) -> Vec<usize> {
    LineLayout::new(line, Some(editor::wrap_width_for(width))).starts
}

pub fn build_preview(pane: &Pane) -> PreviewContent {
    // A changed file's diff, in the Changes view or the listing; a whole
    // new directory there is listed.
    if let Some(request) = diff_request(pane) {
        if request.kind == DiffKind::Untracked && request.path.ends_with('/') {
            return match list_dir(&request.file(), pane.hide_hidden) {
                Ok(entries) => PreviewContent::Directory(entries),
                Err(err) => PreviewContent::Error(err.to_string()),
            };
        }
        return read_diff(request, pane.git.generation, pane.readable_diff);
    }
    // A change's file itself (F3 there: Text or Hex), or a binary one.
    if pane.in_changes() {
        return match changed_file(pane) {
            Some(path) => match fs::metadata(&path) {
                Ok(meta) => read_file(&path, &meta),
                Err(err) => PreviewContent::Error(err.to_string()),
            },
            None => PreviewContent::Empty,
        };
    }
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
    match compressed_kind(pane) {
        Some(kind) => read_compressed(&path, &meta, kind),
        None => read_file(&path, &meta),
    }
}

/// Whether the quick view shows what's under the pane's cursor
/// decompressed, and from what: a single `.gz` or `.xz` file on disk
/// (`data.json.xz`) — not a tar, which is an archive, not one inside an
/// archive, and not one whose diff git has to show.
pub fn compressed_kind(pane: &Pane) -> Option<Compressed> {
    if pane.in_archive() || pane.in_changes() {
        return None;
    }
    let entry = pane.selected_entry()?;
    if entry.is_dir {
        return None;
    }
    let (kind, _) = archive::compressed_of(entry.leaf())?;
    // Asked last: whether a changed file's diff shows reads the file.
    diff_request(pane).is_none().then_some(kind)
}

/// The name syntax colours go by for the file under the pane's cursor:
/// its own, its name in an archive, or — a single compressed file — the
/// name of what it unpacks to (`data.json` for `data.json.xz`).
pub fn syntax_name(pane: &Pane) -> Option<String> {
    if pane.in_changes() {
        let path = changed_file(pane)?;
        return Some(path.file_name()?.to_string_lossy().into_owned());
    }
    let entry = pane.selected_entry()?;
    if entry.is_dir {
        return None;
    }
    if compressed_kind(pane).is_some() {
        return archive::compressed_of(entry.leaf()).map(|(_, inner)| inner.to_string());
    }
    Some(entry.leaf().to_string())
}

/// The bytes the hex view shows for what's under the pane's cursor, if
/// it's a file: one on disk as it is now (read where the view is, see
/// `hex::read_window`), or the start of one in an archive or of what a
/// single compressed file unpacks to, as the preview read it. `None` for
/// a listing or a diff, and while that start is still being read or
/// couldn't be — the preview then says so as usual.
pub fn hex_source(pane: &Pane) -> Option<HexData> {
    if diff_request(pane).is_some() {
        return None;
    }
    if pane.in_changes() {
        return file_hex(changed_file(pane)?);
    }
    let entry = pane.selected_entry().filter(|entry| !entry.is_dir)?;
    if pane.in_archive() {
        let (archive, inner) = pane.selected_inner()?;
        let archive = Arc::clone(archive);
        // Starts the read, or picks it up.
        let _ = read_archive_file(&archive, &inner);
        let bytes = LAST_ARCHIVE_FILE.with(|cell| {
            cell.borrow()
                .as_ref()
                .filter(|((at, path), _, _)| Arc::ptr_eq(at, &archive) && *path == inner)
                .and_then(|(_, _, bytes)| bytes.clone())
        })?;
        let len = bytes.len() as u64;
        return Some(HexData {
            source: HexSource::Buffer(bytes),
            len,
            size: Some(entry.size.max(len)),
            cut: entry.size > len,
        });
    }
    let path = pane.preview_target()?;
    if let Some(kind) = compressed_kind(pane) {
        let meta = fs::metadata(&path).ok().filter(fs::Metadata::is_file)?;
        let _ = read_compressed(&path, &meta, kind);
        let (bytes, cut) = LAST_COMPRESSED.with(|cell| {
            cell.borrow()
                .as_ref()
                .filter(|((at, _, _), _, _, _)| *at == path)
                .and_then(|(_, _, cut, bytes)| bytes.clone().map(|bytes| (bytes, *cut)))
        })?;
        let len = bytes.len() as u64;
        return Some(HexData {
            source: HexSource::Buffer(bytes),
            len,
            size: (!cut).then_some(len),
            cut,
        });
    }
    file_hex(path)
}

/// The hex view's bytes of the file on disk at `path`, read where the
/// view is.
fn file_hex(path: PathBuf) -> Option<HexData> {
    let meta = fs::metadata(&path).ok().filter(fs::Metadata::is_file)?;
    Some(HexData {
        source: HexSource::File {
            path,
            modified: meta.modified().ok(),
        },
        len: meta.len(),
        size: Some(meta.len()),
        cut: false,
    })
}

/// The picture the quick view shows for what's under the pane's cursor, if
/// it's one it can show (`graphics`: the terminal's been found able to):
/// an image file on disk — in the Changes view too, when not a diff.
pub fn picture_target(pane: &Pane, graphics: bool) -> Option<PathBuf> {
    if !graphics || diff_request(pane).is_some() {
        return None;
    }
    if pane.in_changes() {
        let path = changed_file(pane)?;
        let name = path.file_name()?.to_string_lossy();
        return is_image(&name).then_some(path);
    }
    let entry = pane.selected_entry()?;
    if !graphics || pane.in_archive() || entry.is_dir || !is_image(&entry.name) {
        return None;
    }
    pane.preview_target()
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

/// The single compressed file last previewed — which one, as it was then —
/// what it showed, whether that's only its start (the read limit
/// reached), and the bytes it unpacked to (for the hex view; none when it
/// failed).
type CachedCompressed = (
    (PathBuf, Option<SystemTime>, u64),
    PreviewContent,
    bool,
    Option<Rc<Vec<u8>>>,
);

thread_local! {
    /// Like `LAST_FILE`, for a single compressed file, and failures kept
    /// too: decompressing the start of a damaged file again on every redraw
    /// would only fail again.
    static LAST_COMPRESSED: RefCell<Option<CachedCompressed>> = const { RefCell::new(None) };
}

/// The start of the single compressed file at `path`, decompressed: up
/// to `PREVIEW_READ_LIMIT` of what it unpacks to, never more. As binary,
/// its size is the one on disk (what it unpacks to isn't known without
/// reading it all).
fn read_compressed(path: &Path, meta: &fs::Metadata, kind: Compressed) -> PreviewContent {
    let key = (path.to_path_buf(), meta.modified().ok(), meta.len());
    let cached = LAST_COMPRESSED.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|(at, _, _, _)| *at == key)
            .map(|(_, content, _, _)| content.clone_with_errors())
    });
    if let Some(content) = cached {
        return content;
    }
    // Not being able to open it can change without the file changing
    // (its permissions): that's not kept.
    if let Err(err) = File::open(path) {
        return PreviewContent::Error(err.to_string());
    }
    let (content, cut, bytes) =
        match archive::read_decompressed_prefix(path, kind, PREVIEW_READ_LIMIT) {
            Ok(buf) => {
                let cut = buf.len() >= PREVIEW_READ_LIMIT;
                let text_size = (!cut).then_some(buf.len() as u64);
                let content = content_of(&buf, meta.len(), text_size, cut);
                (content, cut, Some(Rc::new(buf)))
            }
            Err(err) => (PreviewContent::Error(format!("{err:#}")), false, None),
        };
    let copy = content.clone_with_errors();
    LAST_COMPRESSED.with(|cell| *cell.borrow_mut() = Some((key, copy, cut, bytes)));
    content
}

/// Whether the quick view of the single compressed file at `path` shows
/// only the start of what it unpacks to: as with a big file, find then
/// says it searches the first megabyte.
pub fn decompressed_is_cut(path: &Path) -> bool {
    LAST_COMPRESSED.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|((at, _, _), _, cut, _)| at == path && *cut)
    })
}

/// The file in an archive last previewed: which archive (held, so it can't
/// be another one at the same address), the path in it, what it showed,
/// and the bytes read (for the hex view; none when it failed).
type CachedArchiveFile = ((Arc<Archive>, String), PreviewContent, Option<Rc<Vec<u8>>>);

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
        || DIFF_READ.with(|cell| cell.borrow().is_some())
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
            .filter(|((at, path), _, _)| Arc::ptr_eq(at, archive) && path == inner)
            .map(|(_, content, _)| content.clone_with_errors())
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
    let (content, bytes) = match result {
        Ok(buf) => {
            // Not found in the listing: at least what was read.
            let size = size.max(buf.len() as u64);
            let cut = size > buf.len() as u64;
            (content_of(&buf, size, Some(size), cut), Some(Rc::new(buf)))
        }
        Err(err) => (PreviewContent::Error(format!("{err:#}")), None),
    };
    let copy = content.clone_with_errors();
    LAST_ARCHIVE_FILE.with(|cell| {
        *cell.borrow_mut() = Some(((Arc::clone(archive), inner.to_string()), copy, bytes))
    });
    content
}

/// The diff the quick view shows for what's under the pane's cursor, if
/// it shows one: the change's (`change_request`), unless F3 has switched
/// to the file itself (`Pane::show_file`), or that file is binary — whose
/// diff says no more than that it differs, so the file is shown as any
/// binary file is (hex, or the picture).
pub fn diff_request(pane: &Pane) -> Option<DiffRequest> {
    let request = change_request(pane)?;
    let shows_file =
        changed_file_of(pane, &request).is_some_and(|path| pane.show_file || is_binary_file(&path));
    (!shows_file).then_some(request)
}

/// The work-tree file of the change under the pane's cursor, if it's
/// there as a regular file: what F3 cycles to from the diff (Text, Hex).
/// Not a directory, nor a file in an unpushed commit (its diff is of the
/// commit, not of the file as it is now).
pub fn changed_file(pane: &Pane) -> Option<PathBuf> {
    changed_file_of(pane, &change_request(pane)?)
}

fn changed_file_of(pane: &Pane, request: &DiffRequest) -> Option<PathBuf> {
    if request.kind == DiffKind::Commit || request.path.ends_with('/') {
        return None;
    }
    let file = if pane.in_changes() {
        // A deletion's row is the deletion, even with a file of that name
        // back in the work tree (untracked: a row of its own).
        if pane.selected_change().is_some_and(|row| row.letter == 'D') {
            return None;
        }
        request.file()
    } else {
        pane.preview_target()?
    };
    fs::metadata(&file)
        .is_ok_and(|meta| meta.is_file())
        .then_some(file)
}

/// Whether the file at `path` is binary as the preview has it (a NUL in
/// its start): read as the preview reads it, and kept the same way.
fn is_binary_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| matches!(read_file(path, &meta), PreviewContent::Binary(_)))
}

/// Whether what's under the pane's cursor is a changed file shown as a
/// binary one, not as its diff: what the status bar says ("modified
/// (binary)", or "new (binary)" for an untracked one in the Changes view).
pub fn changed_binary_note(pane: &Pane) -> Option<&'static str> {
    let request = change_request(pane)?;
    let path = changed_file_of(pane, &request)?;
    if !is_binary_file(&path) {
        return None;
    }
    Some(match request.kind {
        DiffKind::Untracked => "new (binary)",
        _ => "modified (binary)",
    })
}

/// What the quick view could show of the changed text file under the
/// pane's cursor: its diff, its text, its bytes — F3 goes round them
/// (`App::cycle_preview_view`). `false` for anything else.
pub fn cycles_diff(pane: &Pane) -> bool {
    change_request(pane)
        .and_then(|request| changed_file_of(pane, &request))
        .is_some_and(|path| !is_binary_file(&path))
}

/// The file the quick view's text is of, for find: the entry under the
/// cursor, or in the Changes view the change's file.
pub fn text_target(pane: &Pane) -> Option<PathBuf> {
    if pane.in_changes() {
        changed_file(pane)
    } else {
        pane.preview_target()
    }
}

/// The diff F3 shows for what's under the pane's cursor, if it's one: a
/// row of the Changes view or a file in a commit entered there, or in the listing a file git has as changed
/// (against HEAD). A new file there, and anything unchanged, keeps the
/// plain preview.
pub fn change_request(pane: &Pane) -> Option<DiffRequest> {
    let view = pane.git.view.as_ref()?;
    if let Some(changes) = &pane.changes {
        // A file in an unpushed commit: what the commit did to it.
        if let Some((commit, file)) = changes.selected_commit_file() {
            return Some(DiffRequest {
                root: view.status.root.clone(),
                kind: DiffKind::Commit,
                path: file.path.clone(),
                orig_path: file.orig_path.clone(),
                commit: Some(commit.clone()),
            });
        }
        let row = changes.selected_row()?;
        return Some(DiffRequest {
            root: view.status.root.clone(),
            kind: row.diff_kind(),
            path: row.path.clone(),
            orig_path: row.orig_path.clone(),
            commit: None,
        });
    }
    if pane.in_archive() {
        return None;
    }
    let entry = pane.selected_entry().filter(|entry| !entry.is_dir)?;
    // A row deep in the tree is looked up where it is (its name is its
    // path from the pane's directory, as git's prefix is to it).
    if pane.git_kind_of(entry)? == crate::git::Kind::Untracked {
        return None;
    }
    let path = format!("{}{}", view.prefix, entry.name);
    let change = view.status.changes.get(&path);
    // Removed from the index but still here, untracked: what's on disk is
    // the file, not a deletion.
    if change.is_some_and(|change| change.worktree == '?') {
        return None;
    }
    let orig_path = change.and_then(|change| change.orig_path.clone());
    Some(DiffRequest {
        root: view.status.root.clone(),
        kind: DiffKind::Head,
        path,
        orig_path,
        commit: None,
    })
}

/// A diff as asked for: the request, the status it was asked under (see
/// `GitState::generation`), and how the file looked then — a change to
/// either asks git again.
type DiffKey = (DiffRequest, u64, Option<(Option<SystemTime>, u64)>);

/// A diff both ways it can be shown, each line numbered: as git gives it,
/// and readable (see `git_diff::readable`).
struct DiffViews {
    git: Rc<DiffText>,
    readable: Rc<DiffText>,
}

type DiffResult = Result<DiffViews, String>;

/// A diff got off the UI thread: git's view and the readable one.
type DiffPair = (DiffText, DiffText);

/// Gets the diff `request` asks for, numbered, and its readable view.
fn diff_views(request: &DiffRequest) -> anyhow::Result<DiffPair> {
    let git = git_diff::numbered(git_diff::run(request)?);
    let readable = git_diff::readable(&git);
    Ok((git, readable))
}

thread_local! {
    /// The diff last shown, failures too: asked for on every redraw.
    static LAST_DIFF: RefCell<Option<(DiffKey, DiffResult)>> = const { RefCell::new(None) };
    /// The diff being got, on a thread of its own, if any: only the one
    /// last asked for.
    static DIFF_READ: RefCell<Option<(DiffKey, Background<DiffPair>)>> =
        const { RefCell::new(None) };
}

/// Stops getting a diff unless it's for `request` (the cursor moved on, or
/// the quick view closed): what it finds is dropped, never shown.
pub fn cancel_diff_unless(request: Option<&DiffRequest>) {
    DIFF_READ.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|((asked, _, _), _)| Some(asked) != request)
        {
            *slot = None;
        }
    });
}

/// The diff in `result` as shown: `readable`, or as git gives it.
fn diff_content(result: &DiffResult, readable: bool) -> PreviewContent {
    match result {
        Ok(views) if readable => PreviewContent::Diff(Rc::clone(&views.readable)),
        Ok(views) => PreviewContent::Diff(Rc::clone(&views.git)),
        Err(message) => PreviewContent::Error(message.clone()),
    }
}

/// The diff `request` asks for, got off the UI thread: `Loading` until it's
/// there — or, when it's the same file's diff asked again (it or the repo
/// changed), the one shown before, so it doesn't flash. In the readable
/// view, with `readable`.
fn read_diff(request: DiffRequest, generation: u64, readable: bool) -> PreviewContent {
    let stamp = fs::symlink_metadata(request.file())
        .ok()
        .map(|meta| (meta.modified().ok(), meta.len()));
    let key: DiffKey = (request, generation, stamp);
    let last = LAST_DIFF.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|(at, _)| at.0 == key.0)
            .map(|(at, result)| (*at == key, diff_content(result, readable)))
    });
    if let Some((true, content)) = last {
        return content;
    }
    let result = DIFF_READ.with(|cell| {
        let mut slot = cell.borrow_mut();
        match slot.take() {
            Some((at, reading)) if at == key => {
                let result = reading.try_take();
                if result.is_none() {
                    *slot = Some((at, reading));
                }
                result
            }
            // Another one's: dropped, which lets go of it.
            _ => {
                let request = key.0.clone();
                let reading = Background::spawn(move |_| diff_views(&request));
                let result = reading.wait(READ_GRACE);
                if result.is_none() {
                    *slot = Some((key.clone(), reading));
                }
                result
            }
        }
    });
    let Some(result) = result else {
        return last.map_or(PreviewContent::Loading, |(_, content)| content);
    };
    // The same diff as before (the repo changed, not this file): the one
    // shown is kept, and with it its colours (see `diff_colours`).
    let kept = LAST_DIFF.with(|cell| match cell.borrow().as_ref() {
        Some((at, Ok(views))) if at.0 == key.0 => {
            Some((Rc::clone(&views.git), Rc::clone(&views.readable)))
        }
        _ => None,
    });
    let result = result
        .map(|(git, readable)| match kept {
            Some((old_git, old_readable)) if *old_git == git => DiffViews {
                git: old_git,
                readable: old_readable,
            },
            _ => DiffViews {
                git: Rc::new(git),
                readable: Rc::new(readable),
            },
        })
        .map_err(|err| format!("{err:#}"));
    let content = diff_content(&result, readable);
    LAST_DIFF.with(|cell| *cell.borrow_mut() = Some((key, result)));
    content
}

/// The name a diff's syntax colours go by: its file's (the new one's,
/// for a rename), if what's under the pane's cursor is a diff.
pub fn diff_syntax_name(pane: &Pane) -> Option<String> {
    let request = diff_request(pane)?;
    let name = request.path.rsplit('/').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// A diff's syntax colours, per line, of git's view and of the readable
/// one.
type DiffSpans = (Rc<Vec<LineSpans>>, Rc<Vec<LineSpans>>);

/// The syntax colours of the diff last shown: which diff (both its
/// views, kept to be told by), and its colours — still being worked out,
/// or done (`None`: there are none, no syntax for it).
struct DiffColouring {
    git: Rc<DiffText>,
    readable: Rc<DiffText>,
    colours: Colouring,
}

enum Colouring {
    Working(Background<Option<(Vec<LineSpans>, Vec<LineSpans>)>>),
    Done(Option<DiffSpans>),
}

thread_local! {
    static DIFF_COLOURS: RefCell<Option<DiffColouring>> = const { RefCell::new(None) };
}

/// The syntax colours of `diff` (as shown, from `build_preview`), of a
/// file called `name`: one per line, of the code only (see
/// `git_diff::syntax_colours`). Worked out off the UI thread, both views at
/// once, the first time they're asked for; `None` till they've come —
/// though a diff that takes no longer than a moment is coloured from its
/// first frame.
pub fn diff_colours(diff: &Rc<DiffText>, name: &str) -> Option<Rc<Vec<LineSpans>>> {
    if !crate::syntax::AVAILABLE {
        return None;
    }
    DIFF_COLOURS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let known = slot
            .as_ref()
            .is_some_and(|c| Rc::ptr_eq(&c.git, diff) || Rc::ptr_eq(&c.readable, diff));
        if !known {
            // The old one's dropped first, which stops it.
            *slot = None;
            let (git, readable) = LAST_DIFF.with(|cell| match cell.borrow().as_ref() {
                Some((_, Ok(views)))
                    if Rc::ptr_eq(&views.git, diff) || Rc::ptr_eq(&views.readable, diff) =>
                {
                    Some((Rc::clone(&views.git), Rc::clone(&views.readable)))
                }
                _ => None,
            })?;
            let lines = (*git).clone();
            let classes = readable.classes.clone();
            let name = name.to_string();
            let work = Background::spawn(move |cancel| {
                Ok(git_diff::syntax_colours(&lines, &classes, &name, cancel))
            });
            let colours = match work.wait(READ_GRACE) {
                Some(done) => Colouring::Done(done.ok().flatten().map(shared)),
                None => Colouring::Working(work),
            };
            *slot = Some(DiffColouring {
                git,
                readable,
                colours,
            });
        }
        let colouring = slot.as_mut()?;
        if let Colouring::Working(work) = &colouring.colours
            && let Some(done) = work.try_take()
        {
            colouring.colours = Colouring::Done(done.ok().flatten().map(shared));
        }
        let Colouring::Done(Some((git, readable))) = &colouring.colours else {
            return None;
        };
        Some(Rc::clone(if Rc::ptr_eq(&colouring.git, diff) {
            git
        } else {
            readable
        }))
    })
}

fn shared((git, readable): (Vec<LineSpans>, Vec<LineSpans>)) -> DiffSpans {
    (Rc::new(git), Rc::new(readable))
}

/// Whether a diff's syntax colours are being worked out: the main loop
/// then redraws more often, to show them once they're there. Taken here
/// too once done, so it never stays pending with nothing drawn to ask.
pub fn diff_colours_pending() -> bool {
    DIFF_COLOURS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let Some(colouring) = slot.as_mut() else {
            return false;
        };
        let Colouring::Working(work) = &colouring.colours else {
            return false;
        };
        match work.try_take() {
            Some(done) => {
                colouring.colours = Colouring::Done(done.ok().flatten().map(shared));
                false
            }
            None => true,
        }
    })
}

/// Stops working out a diff's colours, and lets go of them: the preview
/// shows something else now, or no colours.
pub fn forget_diff_colours() {
    DIFF_COLOURS.with(|cell| *cell.borrow_mut() = None);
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
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) => return PreviewContent::Error(err.to_string()),
    };
    // Read until the limit or the end: one `read` can stop short (a network
    // or FUSE file system hands a file over in pieces), which cut the
    // preview at the first piece.
    let mut buf = Vec::new();
    if let Err(err) = file.take(PREVIEW_READ_LIMIT as u64).read_to_end(&mut buf) {
        return PreviewContent::Error(err.to_string());
    }
    let cut = size > buf.len() as u64;
    content_of(&buf, size, Some(size), cut)
}

/// The start of a file, `size` bytes in all, as the preview shows it.
/// As text, `text_size` is its whole size if known (a compressed file's
/// unpacked size isn't, unless it was all read) and `cut` whether `buf`
/// is only its start.
fn content_of(buf: &[u8], size: u64, text_size: Option<u64>, cut: bool) -> PreviewContent {
    if buf.contains(&0u8) {
        return PreviewContent::Binary(size);
    }
    // Valid UTF-8 — a cut that splits the last character aside.
    let valid = match std::str::from_utf8(buf) {
        Ok(_) => true,
        Err(err) => cut && err.error_len().is_none(),
    };
    let text = String::from_utf8_lossy(buf);
    // An invisible byte order mark, dropped as the editor drops it, so
    // the text (and find's columns in it) are the same in both.
    let (bom, text) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, &*text),
    };
    let lines: Arc<Vec<String>> = Arc::new(text.lines().map(str::to_string).collect());
    let stats = TextStats {
        lines: lines.len(),
        words: text.split_whitespace().count(),
        size: text_size,
        cut,
        encoding: match (valid, bom) {
            (true, true) => Some("UTF-8 BOM"),
            (true, false) => Some("UTF-8"),
            (false, _) => None,
        },
    };
    let ends_with_newline = !cut && text.ends_with('\n');
    PreviewContent::Text(Arc::new(TextPreview {
        lines,
        stats,
        ends_with_newline,
    }))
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

    fn stats(content: &PreviewContent) -> TextStats {
        match content {
            PreviewContent::Text(text) => text.stats,
            _ => panic!("not text"),
        }
    }

    /// What the status line says of a text: counted as it's read, its
    /// encoding only when it's valid UTF-8 (a BOM said), and of a cut one
    /// the counts marked as of its start.
    #[test]
    fn a_text_is_counted_as_it_is_read() {
        let text = content_of(b"one two\n  three\tfour\n\nfive", 30, Some(30), false);
        assert_eq!(
            stats(&text),
            TextStats {
                lines: 4,
                words: 5,
                size: Some(30),
                cut: false,
                encoding: Some("UTF-8"),
            }
        );
        let bom = content_of("\u{feff}a b\n".as_bytes(), 7, Some(7), false);
        assert_eq!(stats(&bom).encoding, Some("UTF-8 BOM"));
        assert_eq!((stats(&bom).lines, stats(&bom).words), (1, 2));
        // Latin-1 "zażółć": shown, but not called UTF-8.
        let latin = content_of(b"za\xbf\xf3\xb3\xe6\n", 7, Some(7), false);
        assert_eq!(stats(&latin).encoding, None);
        // Cut in the middle of "ż": still UTF-8.
        let cut = content_of("a ż".as_bytes().split_at(3).0, 100, Some(100), true);
        assert_eq!(stats(&cut).encoding, Some("UTF-8"));
        assert!(stats(&cut).cut);
        let empty = content_of(b"", 0, Some(0), false);
        assert_eq!((stats(&empty).lines, stats(&empty).words), (0, 0));
    }

    #[test]
    fn a_big_file_is_counted_only_as_far_as_it_was_read() {
        let base = crate::fs_ops::test_dir("pc_test_preview_big_stats");
        // Six bytes a line: the limit cuts one in two.
        let mut text = "words\n".repeat(PREVIEW_READ_LIMIT / 6 + 10);
        text.push_str("tail\n");
        fs::write(base.join("big.txt"), &text).unwrap();
        fs::write(base.join("small.txt"), "a b\n").unwrap();
        let mut pane = Pane::new(base.clone(), false).unwrap();
        pane.selected = pane
            .entries
            .iter()
            .position(|e| e.name == "big.txt")
            .unwrap();
        let big = stats(&build_preview(&pane));
        assert!(big.cut);
        assert_eq!(big.size, Some(text.len() as u64), "the whole file's");
        assert_eq!(big.lines, PREVIEW_READ_LIMIT / 6 + 1, "a cut line too");
        pane.selected = pane
            .entries
            .iter()
            .position(|e| e.name == "small.txt")
            .unwrap();
        let small = stats(&build_preview(&pane));
        assert!(!small.cut);
        assert_eq!((small.lines, small.words, small.size), (1, 2, Some(4)));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn syntax_goes_by_the_name_of_what_a_compressed_file_unpacks_to() {
        let base = crate::fs_ops::test_dir("pc_test_preview_syntax_name");
        fs::write(base.join("data.json.xz"), b"").unwrap();
        fs::write(base.join("main.rs"), b"").unwrap();
        let mut pane = Pane::new(base.clone(), false).unwrap();
        let mut name_of = |file: &str| {
            pane.selected = pane.entries.iter().position(|e| e.name == file).unwrap();
            syntax_name(&pane)
        };
        assert_eq!(name_of("data.json.xz").as_deref(), Some("data.json"));
        assert_eq!(name_of("main.rs").as_deref(), Some("main.rs"));
        assert_eq!(name_of(".."), None);
        fs::remove_dir_all(&base).unwrap();
    }
}
