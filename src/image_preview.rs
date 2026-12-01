//! Images in the quick-view pane, drawn with whatever the terminal offers:
//! Sixel, Kitty or iTerm2 graphics, or colored half blocks as a fallback.
//! Decoding and encoding can take a while for a big photo, so both happen on
//! a worker thread and the pane says "Loading" until the result is in.
//!
//! Kitty graphics keep every picture sent in the terminal's memory until it
//! is deleted, so the old one is deleted between frames before a new one is
//! drawn (see `before_frame`), and when the preview closes.

#[cfg(unix)]
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::SystemTime;
#[cfg(unix)]
use std::time::{Duration, Instant};

use crate::logging;
use image::imageops::FilterType;
use ratatui::layout::Size;
use ratatui_image::picker::cap_parser::Parser;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::{FontSize, Resize};

/// One picture at one size; a modified file, a resized pane or a zoomed
/// terminal font (cells of a new size in pixels) needs a new encode.
#[derive(Clone, PartialEq, Eq)]
struct Key {
    path: PathBuf,
    modified: Option<SystemTime>,
    size: Size,
    /// Pixels per cell, width and height.
    cell: (u16, u16),
}

type Encoded = Result<Protocol, String>;

pub enum ImageState<'a> {
    Loading,
    Ready(&'a Protocol),
    Failed(&'a str),
}

#[derive(Default)]
pub struct ImagePreview {
    /// How to talk to this terminal; `None` until asked (`detect`).
    picker: Option<Picker>,
    /// The cell size in pixels as the kernel last reported it (the window's
    /// pixel size over its columns and rows), to notice the font being
    /// zoomed. Compared only with itself: the picker's own size comes from
    /// asking the terminal, which may round differently.
    measured: Option<(u16, u16)>,
    finished: Option<(Key, Encoded)>,
    /// At most one worker at a time: holding an arrow key over a folder of
    /// photos shouldn't decode each of them, only whichever is selected when
    /// the current one is done.
    working: Option<(Key, Receiver<Encoded>)>,
    /// A Kitty picture may be in the terminal's memory and wasn't deleted.
    kitty_sent: bool,
}

impl ImagePreview {
    pub fn is_detected(&self) -> bool {
        self.picker.is_some()
    }

    /// Asks the terminal what it can do. It answers over stdin, so this runs
    /// between frames and only once an image is first previewed: a terminal
    /// that never answers costs a moment's wait then, not at every start.
    pub fn detect(&mut self) {
        // The full query reads stdin on a thread of its own and leaves it
        // blocked if no answer comes. It would then swallow the next reply or
        // key meant for us (a missing cursor position report is fatal to
        // `Terminal::clear`), so it only runs once something is known to
        // answer. Building this picker also lets graphics through tmux.
        let fallback = Picker::halfblocks();
        let answered = terminal_answers(fallback.tmux_detected());
        let picker = if answered {
            Picker::from_query_stdio().unwrap_or(fallback)
        } else {
            fallback
        };
        self.measured = measure_cell();
        // Answers "why am I getting blocks?" from Ctrl+L.
        logging::log_info(&format!(
            "Image preview: {:?}, cell {:?} (window says {:?}), tmux {}, terminal answered {answered}",
            picker.protocol_type(),
            picker.font_size(),
            self.measured,
            picker.tmux_detected(),
        ));
        self.picker = Some(picker);
    }

    /// Checks whether the terminal's font was zoomed since the last look,
    /// and if so encodes pictures for the new cell size from now on. True
    /// when it changed: the caller should clear the screen, so nothing drawn
    /// for the old size stays behind. Cheap (one ioctl); called every frame.
    pub fn refresh_cell_size(&mut self) -> bool {
        if self.picker.is_none() {
            return false;
        }
        self.apply_cell_size(measure_cell())
    }

    fn apply_cell_size(&mut self, measured: Option<(u16, u16)>) -> bool {
        let Some(picker) = &self.picker else {
            return false;
        };
        // Blocks are drawn in characters, whatever their size in pixels.
        if picker.protocol_type() == ProtocolType::Halfblocks {
            return false;
        }
        // No pixel size from the kernel: stay with what the terminal said.
        let Some(cell) = measured else {
            return false;
        };
        if self.measured == Some(cell) {
            return false;
        }
        // The first reading only sets the baseline: the cell size the
        // terminal answered with stays until the font really changes.
        if self.measured.replace(cell).is_none() {
            return false;
        }
        logging::log_info(&format!(
            "Image preview: cell now {cell:?} (was {:?})",
            picker.font_size()
        ));
        self.picker = Some(with_cell_size(picker, FontSize::from(cell)));
        // The key no longer matches it anyway; don't keep it around.
        self.finished = None;
        true
    }

    #[cfg(test)]
    pub fn set_picker(&mut self, picker: Picker) {
        self.picker = Some(picker);
    }

    pub fn is_loading(&self) -> bool {
        self.working.is_some()
    }

    fn is_kitty(&self) -> bool {
        self.picker
            .as_ref()
            .is_some_and(|picker| picker.protocol_type() == ProtocolType::Kitty)
    }

    /// Called between frames; what to write to the terminal before the next
    /// one, if anything. With Kitty graphics a finished picture is only taken
    /// here, never mid-draw, so the one sent before can be deleted ahead of
    /// it: written inside the same synchronized update as the frame that
    /// sends the new one, the swap doesn't flicker. With the quick view
    /// closed (`open` false) the picture is deleted and forgotten.
    pub fn before_frame(&mut self, open: bool) -> Option<String> {
        if !self.is_kitty() {
            return None;
        }
        if !open {
            return self.close();
        }
        if !self.collect_finished() {
            return None;
        }
        let sent_before = std::mem::replace(&mut self.kitty_sent, true);
        sent_before.then(|| self.kitty_delete())
    }

    /// Deletes the Kitty picture from the terminal, if one was sent: for the
    /// quick view closing and the app quitting. The picture is forgotten, as
    /// it can't be drawn again without being sent again.
    pub fn close(&mut self) -> Option<String> {
        if !self.is_kitty() || !self.kitty_sent {
            return None;
        }
        self.kitty_sent = false;
        self.finished = None;
        Some(self.kitty_delete())
    }

    fn kitty_delete(&self) -> String {
        kitty_delete_all(self.picker.as_ref().is_some_and(Picker::tmux_detected))
    }

    /// What to show for `path` in `size` cells right now, starting the work
    /// if it hasn't been done yet. Called on every draw.
    pub fn state_for(&mut self, path: &Path, size: Size) -> ImageState<'_> {
        // Kitty pictures are taken in `before_frame`.
        if !self.is_kitty() {
            self.collect_finished();
        }
        let Some(cell) = self.picker.as_ref().map(|p| pixels(p.font_size())) else {
            return ImageState::Loading;
        };
        let key = Key {
            path: path.to_path_buf(),
            modified: std::fs::metadata(path).and_then(|m| m.modified()).ok(),
            size,
            cell,
        };
        if self.finished.as_ref().is_none_or(|(done, _)| *done != key) {
            self.start(&key);
            return ImageState::Loading;
        }
        match self.finished.as_ref() {
            Some((_, Ok(protocol))) => ImageState::Ready(protocol),
            Some((_, Err(message))) => ImageState::Failed(message),
            None => ImageState::Loading,
        }
    }

    /// Takes the worker's result if it's in; true for a picture.
    fn collect_finished(&mut self) -> bool {
        let Some((key, receiver)) = &self.working else {
            return false;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("the preview worker crashed".to_string()),
        };
        let picture = result.is_ok();
        self.finished = Some((key.clone(), result));
        self.working = None;
        picture
    }

    fn start(&mut self, key: &Key) {
        let Some(picker) = self.picker.clone() else {
            return;
        };
        if self.working.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let path = key.path.clone();
        let size = key.size;
        thread::spawn(move || {
            let _ = sender.send(encode(&picker, &path, size));
        });
        self.working = Some((key.clone(), receiver));
    }
}

/// The same picker, for cells of `cell` pixels. The library has no setter,
/// and its constructor from a size guesses the protocol from the
/// environment, so the one found by asking the terminal is put back.
fn with_cell_size(picker: &Picker, cell: FontSize) -> Picker {
    #[allow(deprecated)]
    let mut resized = Picker::from_fontsize(cell);
    resized.set_protocol_type(picker.protocol_type());
    resized
}

/// The cell size in pixels from the window size the kernel keeps for the
/// terminal (TIOCGWINSZ). No stdin involved, so it can't eat a key press.
fn measure_cell() -> Option<(u16, u16)> {
    let size = crossterm::terminal::window_size().ok()?;
    cell_size(size.columns, size.rows, size.width, size.height)
}

/// Whole pixels per cell, rounded down so a picture fitted with it is never
/// wider than its cells; `None` when the terminal doesn't report pixels.
fn cell_size(columns: u16, rows: u16, width: u16, height: u16) -> Option<(u16, u16)> {
    if columns == 0 || rows == 0 {
        return None;
    }
    let cell = (width / columns, height / rows);
    (cell.0 > 0 && cell.1 > 0).then_some(cell)
}

/// The Kitty command deleting every picture and freeing its data. The
/// library places pictures virtually (Unicode placeholders) under a random
/// id it keeps to itself, and "delete all" (`d=A`) leaves virtual placements
/// alone, so it deletes by id range instead: every id there is (0 isn't one).
/// Uppercase frees the data, not just the placements. Under tmux it's passed
/// through the way the library passes its own pictures.
fn kitty_delete_all(is_tmux: bool) -> String {
    let (start, escape, end) = Parser::tmux_start_escape_end(is_tmux);
    format!("{start}{escape}_Ga=d,d=R,x=1,y=4294967295,q=2{escape}\\{end}")
}

fn pixels(font: FontSize) -> (u16, u16) {
    (font.width, font.height)
}

/// Sends a status request the way the full query would, and waits briefly for
/// the reply on this thread.
#[cfg(unix)]
fn terminal_answers(is_tmux: bool) -> bool {
    let (start, escape, end) = Parser::tmux_start_escape_end(is_tmux);
    let mut stdout = std::io::stdout();
    if write!(stdout, "{start}{escape}[5n{end}")
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return false;
    }
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let mut received = Vec::new();
    while !contains_status_reply(&received) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let mut stdin = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // Safety: one valid pollfd, and a buffer of the stated length.
        if unsafe { libc::poll(&mut stdin, 1, left.as_millis() as libc::c_int) } <= 0 {
            return false;
        }
        let mut buf = [0u8; 64];
        let read = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
        if read <= 0 {
            return false;
        }
        received.extend_from_slice(&buf[..read as usize]);
    }
    true
}

/// Elsewhere the full query has a fallback of its own for silent consoles.
#[cfg(not(unix))]
fn terminal_answers(_is_tmux: bool) -> bool {
    true
}

#[cfg(unix)]
const ANSWER_TIMEOUT: Duration = Duration::from_secs(1);

#[cfg(unix)]
fn contains_status_reply(received: &[u8]) -> bool {
    received.windows(4).any(|bytes| bytes == b"\x1b[0n")
}

fn encode(picker: &Picker, path: &Path, size: Size) -> Encoded {
    let picture = image::ImageReader::open(path)
        .map_err(|err| err.to_string())?
        .with_guessed_format()
        .map_err(|err| err.to_string())?
        .decode()
        .map_err(|err| err.to_string())?;
    picker
        .new_protocol(picture, size, Resize::Fit(Some(FilterType::Triangle)))
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(not(unix))]
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    #[test]
    fn recognises_the_status_reply_among_other_input() {
        assert!(contains_status_reply(b"x\x1b[0ny"));
        assert!(!contains_status_reply(b"\x1b[0"));
        assert!(!contains_status_reply(b"\x1b[3n"));
    }

    #[test]
    fn kitty_delete_frees_every_id_also_through_tmux() {
        assert_eq!(
            kitty_delete_all(false),
            "\x1b_Ga=d,d=R,x=1,y=4294967295,q=2\x1b\\"
        );
        assert_eq!(
            kitty_delete_all(true),
            "\x1bPtmux;\x1b\x1b_Ga=d,d=R,x=1,y=4294967295,q=2\x1b\x1b\\\x1b\\"
        );
    }

    #[test]
    fn kitty_pictures_are_deleted_before_the_next_and_on_close() {
        let dir = std::env::temp_dir().join("pc_test_image_preview_kitty");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        write_png(&dir.join("a.png"), 50, 50);
        write_png(&dir.join("b.png"), 50, 50);

        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        // Tests may run inside tmux too.
        let delete = kitty_delete_all(picker.tmux_detected());
        let mut preview = ImagePreview::default();
        preview.set_picker(picker);
        let size = Size::new(10, 10);

        let show = |preview: &mut ImagePreview, name: &str| {
            let path = dir.join(name);
            let start = Instant::now();
            loop {
                // As the main loop does: between frames, then the frame.
                let wrote = preview.before_frame(true);
                if let ImageState::Ready(_) = preview.state_for(&path, size) {
                    return wrote;
                }
                // Never taken mid-draw.
                assert!(wrote.is_none());
                assert!(start.elapsed() < Duration::from_secs(10), "still loading");
                thread::sleep(Duration::from_millis(5));
            }
        };
        // Nothing was sent before the first.
        assert_eq!(show(&mut preview, "a.png"), None);
        assert_eq!(preview.before_frame(true), None);
        assert_eq!(show(&mut preview, "b.png"), Some(delete.clone()));
        // Closing deletes it once; reopening sends it again.
        assert_eq!(preview.before_frame(false), Some(delete.clone()));
        assert_eq!(preview.before_frame(false), None);
        assert_eq!(preview.close(), None);
        assert_eq!(show(&mut preview, "b.png"), None);
        assert_eq!(preview.close(), Some(delete));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn other_protocols_delete_nothing() {
        let mut preview = ImagePreview::default();
        preview.set_picker(sixel_picker());
        preview.kitty_sent = true;
        assert_eq!(preview.before_frame(false), None);
        assert_eq!(preview.close(), None);
    }

    #[test]
    fn cell_size_is_window_pixels_over_cells_rounded_down() {
        assert_eq!(cell_size(80, 24, 800, 480), Some((10, 20)));
        assert_eq!(cell_size(80, 24, 879, 499), Some((10, 20)));
        // Terminals that don't fill in the pixel size.
        assert_eq!(cell_size(80, 24, 0, 0), None);
        assert_eq!(cell_size(0, 0, 800, 480), None);
    }

    fn sixel_picker() -> Picker {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Sixel);
        picker
    }

    #[test]
    fn a_zoomed_font_gives_the_picker_the_new_cell_size() {
        let mut preview = ImagePreview::default();
        preview.set_picker(sixel_picker());
        // The first reading agrees with what the terminal said: no change.
        assert!(!preview.apply_cell_size(Some((10, 20))));
        // Ctrl-: smaller cells.
        assert!(preview.apply_cell_size(Some((5, 10))));
        let picker = preview.picker.as_ref().unwrap();
        assert_eq!(pixels(picker.font_size()), (5, 10));
        assert_eq!(picker.protocol_type(), ProtocolType::Sixel);
        // Same again, or nothing known: nothing to do.
        assert!(!preview.apply_cell_size(Some((5, 10))));
        assert!(!preview.apply_cell_size(None));
    }

    #[test]
    fn the_terminals_answer_stays_until_the_font_changes() {
        let mut preview = ImagePreview::default();
        preview.set_picker(sixel_picker());
        // The window rounds differently from the query: keep the query.
        assert!(!preview.apply_cell_size(Some((9, 19))));
        assert_eq!(
            pixels(preview.picker.as_ref().unwrap().font_size()),
            (10, 20)
        );
        assert!(preview.apply_cell_size(Some((12, 24))));
        assert_eq!(
            pixels(preview.picker.as_ref().unwrap().font_size()),
            (12, 24)
        );
    }

    #[test]
    fn blocks_ignore_the_cell_size() {
        let mut preview = ImagePreview::default();
        preview.set_picker(Picker::halfblocks());
        assert!(!preview.apply_cell_size(Some((5, 10))));
        assert_eq!(
            pixels(preview.picker.as_ref().unwrap().font_size()),
            (10, 20)
        );
    }

    /// The picture's size in pixels from the sixel's raster attributes
    /// (`"Pan;Pad;Ph;Pv`).
    fn sixel_pixels(protocol: &Protocol) -> (u32, u32) {
        let Protocol::Sixel(sixel) = protocol else {
            panic!("expected a sixel");
        };
        let start = sixel.data.find('"').expect("raster attributes") + 1;
        let fields: Vec<u32> = sixel.data[start..]
            .split(|c: char| !c.is_ascii_digit() && c != ';')
            .next()
            .unwrap()
            .split(';')
            .map(|n| n.parse().unwrap())
            .collect();
        (fields[2], fields[3])
    }

    #[test]
    fn a_zoomed_font_refits_the_picture_in_pixels() {
        let dir = std::env::temp_dir().join("pc_test_image_preview_zoom");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        write_png(&path, 2000, 2000);

        let mut preview = ImagePreview::default();
        preview.set_picker(sixel_picker());
        let _ = preview.apply_cell_size(Some((10, 20)));
        let size = Size::new(30, 20);
        wait_until_done(&mut preview, &path, size);
        let ImageState::Ready(big) = preview.state_for(&path, size) else {
            panic!("expected a picture");
        };
        let (w, h) = sixel_pixels(big);
        assert!(w <= 30 * 10 && h <= 20 * 20, "{w}x{h}");
        assert!(w >= 29 * 10, "should fill the width: {w}");

        // Ctrl-: twice the columns and rows, half the pixels each.
        assert!(preview.apply_cell_size(Some((5, 10))));
        let size = Size::new(60, 40);
        assert!(matches!(
            preview.state_for(&path, size),
            ImageState::Loading
        ));
        wait_until_done(&mut preview, &path, size);
        let ImageState::Ready(small) = preview.state_for(&path, size) else {
            panic!("expected a picture");
        };
        let (w, h) = sixel_pixels(small);
        assert!(w <= 60 * 5 && h <= 40 * 10, "{w}x{h}");
        assert!(small.size().width <= 60 && small.size().height <= 40);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn wait_until_done(preview: &mut ImagePreview, path: &Path, size: Size) {
        let start = Instant::now();
        while matches!(preview.state_for(path, size), ImageState::Loading) {
            assert!(start.elapsed() < Duration::from_secs(10), "still loading");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn write_png(path: &Path, width: u32, height: u32) {
        image::RgbImage::from_pixel(width, height, image::Rgb([200, 40, 40]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn encodes_in_the_background_and_fits_the_area() {
        let dir = std::env::temp_dir().join("pc_test_image_preview_fit");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        write_png(&dir.join("a.png"), 400, 400);

        let mut preview = ImagePreview::default();
        preview.set_picker(Picker::halfblocks());
        let size = Size::new(30, 20);
        assert!(matches!(
            preview.state_for(&dir.join("a.png"), size),
            ImageState::Loading
        ));
        wait_until_done(&mut preview, &dir.join("a.png"), size);
        match preview.state_for(&dir.join("a.png"), size) {
            ImageState::Ready(protocol) => {
                let drawn = protocol.size();
                assert!(drawn.width <= 30 && drawn.height <= 20);
            }
            _ => panic!("expected a picture"),
        }
        assert!(!preview.is_loading());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn broken_file_reports_failure() {
        let dir = std::env::temp_dir().join("pc_test_image_preview_broken");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.png"), "not a picture").unwrap();

        let mut preview = ImagePreview::default();
        preview.set_picker(Picker::halfblocks());
        let size = Size::new(30, 20);
        wait_until_done(&mut preview, &dir.join("a.png"), size);
        assert!(matches!(
            preview.state_for(&dir.join("a.png"), size),
            ImageState::Failed(_)
        ));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selection_changing_mid_work_ends_on_the_newest_image() {
        let dir = std::env::temp_dir().join("pc_test_image_preview_newest");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        write_png(&dir.join("a.png"), 50, 50);
        write_png(&dir.join("b.png"), 50, 50);

        let mut preview = ImagePreview::default();
        preview.set_picker(Picker::halfblocks());
        let size = Size::new(10, 10);
        let _ = preview.state_for(&dir.join("a.png"), size);
        wait_until_done(&mut preview, &dir.join("b.png"), size);
        assert!(matches!(
            preview.state_for(&dir.join("b.png"), size),
            ImageState::Ready(_)
        ));
        fs::remove_dir_all(&dir).unwrap();
    }
}
