//! The quick view's hex dump: how a row of bytes is laid out for the pane's
//! width, the CP437 glyphs Norton Commander showed beside them, Goto's
//! offsets, and reading a file on disk a window at a time — a file of
//! gigabytes scrolls without being read through.

use std::borrow::Cow;
use std::cell::{Cell as StdCell, RefCell};
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

/// Bytes 0x01–0x1F as the IBM PC drew them: faces, suits, arrows.
const CONTROL_GLYPHS: [char; 32] = [
    ' ', '☺', '☻', '♥', '♦', '♣', '♠', '•', '◘', '○', '◙', '♂', '♀', '♪', '♫', '☼', //
    '►', '◄', '↕', '‼', '¶', '§', '▬', '↨', '↑', '↓', '→', '←', '∟', '↔', '▲', '▼',
];

/// Bytes 0x80–0xFF in code page 437 (0xFF, a no-break space there, as a
/// plain one).
const HIGH_GLYPHS: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', //
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', //
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', //
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', //
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', //
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀', //
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', //
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', ' ',
];

/// Every byte as the character column shows it: code page 437, as Norton
/// Commander's viewer did — 0x00 blank, 0x7F a house (⌂). Each one cell
/// wide.
pub const CP437: [char; 256] = {
    let mut table = [' '; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = if i < 0x20 {
            CONTROL_GLYPHS[i]
        } else if i < 0x7F {
            i as u8 as char
        } else if i == 0x7F {
            '⌂'
        } else {
            HIGH_GLYPHS[i - 0x80]
        };
        i += 1;
    }
    table
};

/// Whether a byte is a control character (0x00–0x1F, 0x7F): its glyph is
/// drawn dimmed, not to be taken for text.
pub fn is_control(byte: u8) -> bool {
    byte < 0x20 || byte == 0x7F
}

/// How rows are laid out in a pane of some width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HexLayout {
    pub per_row: usize,
    /// Whether the character column fits beside the bytes.
    pub chars: bool,
    /// Hex digits of the offset column: 8, more for a file of 4 GiB or
    /// more.
    pub digits: usize,
}

impl HexLayout {
    /// The widest layout that fits `width` cells for `len` bytes: 16 bytes
    /// a row with their characters, else 8 with them, else 8 without (an
    /// 80-column terminal's pane) — which is also what an even narrower
    /// pane gets, cut at its edge.
    pub fn for_width(width: usize, len: u64) -> Self {
        let digits = offset_digits(len);
        [(16, true), (8, true), (8, false)]
            .into_iter()
            .map(|(per_row, chars)| HexLayout {
                per_row,
                chars,
                digits,
            })
            .find(|layout| layout.row_width() <= width)
            .unwrap_or(HexLayout {
                per_row: 8,
                chars: false,
                digits,
            })
    }

    /// Cells a row takes: offset, two spaces, the bytes (a space between
    /// two, another between groups of 8), and two spaces and the
    /// characters.
    pub fn row_width(&self) -> usize {
        let bytes = self.per_row * 3 - 1 + (self.per_row / 8 - 1);
        let chars = if self.chars { 2 + self.per_row } else { 0 };
        self.digits + 2 + bytes + chars
    }

    /// Rows `len` bytes take.
    pub fn rows(&self, len: u64) -> u64 {
        len.div_ceil(self.per_row as u64)
    }
}

/// Hex digits the offsets of `len` bytes are shown in: 8 up to 4 GiB, then
/// as many as the size needs.
pub fn offset_digits(len: u64) -> usize {
    if len <= 0xFFFF_FFFF {
        8
    } else {
        (64 - len.leading_zeros() as usize).div_ceil(4)
    }
}

/// What a piece of a row is, for its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Offset,
    /// The spaces between columns and bytes.
    Gap,
    Byte,
    /// A `00` byte, dimmed.
    Zero,
    Char,
    /// A control character's glyph, dimmed.
    Control,
}

/// The row of `bytes` starting at `offset`, in pieces of one kind each
/// (neighbours of the same kind joined). A last row short of `per_row`
/// bytes is padded, so its characters stay in their column.
pub fn row_parts(layout: HexLayout, offset: u64, bytes: &[u8]) -> Vec<(Part, String)> {
    fn push(parts: &mut Vec<(Part, String)>, part: Part, text: &str) {
        match parts.last_mut() {
            Some((last, joined)) if *last == part => joined.push_str(text),
            _ => parts.push((part, text.to_string())),
        }
    }
    let mut parts = Vec::new();
    let digits = layout.digits;
    push(&mut parts, Part::Offset, &format!("{offset:0digits$X}"));
    push(&mut parts, Part::Gap, " ");
    for idx in 0..layout.per_row {
        push(&mut parts, Part::Gap, if idx % 8 == 0 { "  " } else { " " });
        match bytes.get(idx) {
            Some(0) => push(&mut parts, Part::Zero, "00"),
            Some(byte) => push(&mut parts, Part::Byte, &format!("{byte:02X}")),
            None => push(&mut parts, Part::Gap, "  "),
        }
    }
    // The first group's lead was two spaces; the row starts with one less.
    if let Some((Part::Gap, gap)) = parts.get_mut(1) {
        gap.pop();
    }
    if layout.chars {
        push(&mut parts, Part::Gap, "  ");
        for &byte in bytes.iter().take(layout.per_row) {
            let part = if is_control(byte) {
                Part::Control
            } else {
                Part::Char
            };
            push(&mut parts, part, &CP437[byte as usize].to_string());
        }
    }
    // Trailing padding of a short last row isn't needed.
    if let Some((Part::Gap, gap)) = parts.last_mut() {
        let kept = gap.trim_end().len();
        gap.truncate(kept);
        if gap.is_empty() {
            parts.pop();
        }
    }
    parts
}

/// The row as plain text, for tests.
#[cfg(test)]
pub fn row_text(layout: HexLayout, offset: u64, bytes: &[u8]) -> String {
    row_parts(layout, offset, bytes)
        .into_iter()
        .map(|(_, text)| text)
        .collect()
}

/// The offset Goto typed: `0x1A40` or `1A40h` in hex, `6720` in decimal,
/// `50%` of the way through. `len` is how many bytes there are to go to;
/// past them is an error saying so.
pub fn parse_goto(input: &str, len: u64) -> Result<u64, String> {
    let typed = input.trim();
    let digits: String = typed.chars().filter(|c| *c != '_' && *c != ' ').collect();
    if digits.is_empty() {
        return Err("Goto: type an offset, e.g. 0x1A40, 1A40h, 6720 or 50%".to_string());
    }
    let not_a_number = || {
        format!("Goto: \"{typed}\" is not an offset (hex is 0x1A40 or 1A40h, decimal 6720, or 50%)")
    };
    let offset = if let Some(percent) = digits.strip_suffix('%') {
        let percent: f64 = percent.parse().map_err(|_| not_a_number())?;
        if !(0.0..=100.0).contains(&percent) {
            return Err(format!("Goto: {typed} is not between 0% and 100%"));
        }
        ((len as f64 * percent / 100.0) as u64).min(len.saturating_sub(1))
    } else if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
        .or_else(|| digits.strip_suffix(['h', 'H']))
    {
        u64::from_str_radix(hex, 16).map_err(|_| not_a_number())?
    } else {
        digits.parse::<u64>().map_err(|_| not_a_number())?
    };
    if offset >= len && offset > 0 {
        return Err(format!(
            "Goto: {typed} is past the end ({len} bytes, last offset 0x{:X})",
            len.saturating_sub(1)
        ));
    }
    Ok(offset)
}

/// What the hex view shows bytes of.
#[derive(Debug, Clone)]
pub enum HexSource {
    /// A file on disk, read a window at a time where the view is (see
    /// `read_window`); as it was when last looked at.
    File {
        path: PathBuf,
        modified: Option<SystemTime>,
    },
    /// The start of a file read into memory: one in an archive, or what a
    /// single compressed file unpacks to.
    Buffer(Rc<Vec<u8>>),
}

/// The bytes the hex view is of.
#[derive(Debug, Clone)]
pub struct HexData {
    pub source: HexSource,
    /// How many bytes there are to show (and scroll, and go to).
    pub len: u64,
    /// The whole file's size, where known (an archive's listing says; what
    /// a compressed file unpacks to isn't known when only its start was).
    pub size: Option<u64>,
    /// Whether that's only the file's start (the read limit reached).
    pub cut: bool,
}

impl HexData {
    /// Up to `count` bytes from `from` (fewer at the end).
    pub fn bytes(&self, from: u64, count: usize) -> io::Result<Cow<'_, [u8]>> {
        match &self.source {
            HexSource::Buffer(buf) => {
                let start = (from.min(buf.len() as u64)) as usize;
                let end = start.saturating_add(count).min(buf.len());
                Ok(Cow::Borrowed(&buf[start..end]))
            }
            HexSource::File { path, modified } => {
                read_window(path, *modified, self.len, from, count).map(Cow::Owned)
            }
        }
    }
}

/// How much of a file on disk is kept in memory around the hex view: one
/// read covers screens of scrolling either way.
pub const WINDOW: u64 = 64 * 1024;

/// The window kept: which file, as it was (modification time, size), where
/// in it, and its bytes.
type Window = ((PathBuf, Option<SystemTime>, u64), u64, Rc<Vec<u8>>);

thread_local! {
    /// The window last read: asked for on every redraw and every key, and
    /// not read again while the view stays in it. A file that changes (a
    /// log growing) has a new size or time, and is read again.
    static LAST_WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
    /// Reads from disk so far, for tests to count.
    static WINDOW_READS: StdCell<usize> = const { StdCell::new(0) };
}

/// Up to `count` bytes from `from` in the file at `path`, `len` bytes long
/// as last seen: from the window kept if it holds them, else read anew — a
/// window centred on them, so a step back reads no more than a step on.
pub fn read_window(
    path: &Path,
    modified: Option<SystemTime>,
    len: u64,
    from: u64,
    count: usize,
) -> io::Result<Vec<u8>> {
    let from = from.min(len);
    let end = from.saturating_add(count as u64).min(len);
    let key = (path.to_path_buf(), modified, len);
    let kept = LAST_WINDOW.with(|cell| {
        cell.borrow().as_ref().and_then(|(at, start, buf)| {
            (*at == key && *start <= from && end <= start + buf.len() as u64).then(|| {
                let lo = (from - start) as usize;
                buf[lo..(end - start) as usize].to_vec()
            })
        })
    });
    if let Some(bytes) = kept {
        return Ok(bytes);
    }
    let wanted = end - from;
    // More than half a window (a huge pane): read just that.
    if wanted > WINDOW / 2 {
        return read_at(path, from, wanted);
    }
    let start = (from + wanted / 2).saturating_sub(WINDOW / 2) / 4096 * 4096;
    let buf = read_at(path, start, WINDOW.min(len - start))?;
    let lo = ((from - start) as usize).min(buf.len());
    let hi = ((end - start) as usize).min(buf.len());
    let bytes = buf[lo..hi].to_vec();
    LAST_WINDOW.with(|cell| *cell.borrow_mut() = Some((key, start, Rc::new(buf))));
    Ok(bytes)
}

/// `count` bytes from `offset` (fewer if the file is shorter now), read
/// until they're all there — a network or FUSE file system can hand them
/// over a piece at a time.
fn read_at(path: &Path, offset: u64, count: u64) -> io::Result<Vec<u8>> {
    WINDOW_READS.with(|reads| reads.set(reads.get() + 1));
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::with_capacity(count as usize);
    file.take(count).read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
pub fn window_reads() -> usize {
    WINDOW_READS.with(StdCell::get)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthChar;

    #[test]
    fn cp437_has_every_byte_one_cell_wide() {
        assert_eq!(CP437.len(), 256);
        for (byte, glyph) in CP437.iter().enumerate() {
            assert_eq!(glyph.width(), Some(1), "byte {byte:#04X} {glyph:?}");
        }
        assert_eq!(CP437[0x00], ' ');
        assert_eq!(CP437[0x01], '☺');
        assert_eq!(CP437[0x1F], '▼');
        assert_eq!(CP437[b'A' as usize], 'A');
        assert_eq!(CP437[0x7F], '⌂');
        assert_eq!(CP437[0x80], 'Ç');
        assert_eq!(CP437[0xB0], '░');
        assert_eq!(CP437[0xC4], '─');
        assert_eq!(CP437[0xE1], 'ß');
        assert_eq!(CP437[0xFE], '■');
        assert_eq!(CP437[0xFF], ' ');
        assert!(is_control(0) && is_control(0x1F) && is_control(0x7F));
        assert!(!is_control(b' ') && !is_control(0x80));
    }

    #[test]
    fn layout_follows_the_width() {
        let wide = HexLayout::for_width(76, 100);
        assert_eq!((wide.per_row, wide.chars, wide.digits), (16, true, 8));
        assert_eq!(wide.row_width(), 76);
        let mid = HexLayout::for_width(75, 100);
        assert_eq!((mid.per_row, mid.chars), (8, true));
        assert_eq!(mid.row_width(), 43);
        // An 80-column terminal's pane: 38 cells inside.
        let narrow = HexLayout::for_width(38, 100);
        assert_eq!((narrow.per_row, narrow.chars), (8, false));
        assert_eq!(narrow.row_width(), 33);
        assert_eq!(HexLayout::for_width(10, 100), narrow);
        assert_eq!(wide.rows(0), 0);
        assert_eq!(wide.rows(16), 1);
        assert_eq!(wide.rows(17), 2);
    }

    #[test]
    fn offsets_widen_from_four_gigabytes() {
        assert_eq!(offset_digits(0), 8);
        assert_eq!(offset_digits(0xFFFF_FFFF), 8);
        assert_eq!(offset_digits(0x1_0000_0000), 9);
        assert_eq!(offset_digits(0x10_0000_0000), 10);
        let layout = HexLayout::for_width(80, 0x1_0000_0000);
        assert_eq!(layout.digits, 9);
        assert_eq!(layout.row_width(), 77);
        assert!(row_text(layout, 0xFFFF_FFF0, b"x").starts_with("0FFFFFFF0  78"));
    }

    #[test]
    fn rows_at_each_width() {
        let bytes = b"Hello World\n\0\0\0\0";
        let wide = HexLayout::for_width(76, 4096);
        assert_eq!(
            row_text(wide, 0x1A40, bytes),
            "00001A40  48 65 6C 6C 6F 20 57 6F  72 6C 64 0A 00 00 00 00  Hello World◙    "
        );
        let mid = HexLayout::for_width(50, 4096);
        assert_eq!(
            row_text(mid, 0x1A40, &bytes[..8]),
            "00001A40  48 65 6C 6C 6F 20 57 6F  Hello Wo"
        );
        let narrow = HexLayout::for_width(38, 4096);
        assert_eq!(
            row_text(narrow, 8, &bytes[8..]),
            "00000008  72 6C 64 0A 00 00 00 00"
        );
        // A short last row keeps its characters in their column.
        assert_eq!(
            row_text(wide, 0x20, b"\x7F\xB0A"),
            "00000020  7F B0 41                                          ⌂░A"
        );
        assert_eq!(row_text(narrow, 0, b"\xFF"), "00000000  FF");
    }

    #[test]
    fn row_parts_mark_zeros_and_control_characters() {
        let layout = HexLayout::for_width(76, 16);
        let parts = row_parts(layout, 0, b"A\0\x01");
        let kinds: Vec<Part> = parts.iter().map(|(part, _)| *part).collect();
        assert_eq!(
            kinds,
            [
                Part::Offset,
                Part::Gap,
                Part::Byte,
                Part::Gap,
                Part::Zero,
                Part::Gap,
                Part::Byte,
                Part::Gap,
                Part::Char,
                Part::Control,
            ]
        );
        assert_eq!(parts[9].1, " ☺");
    }

    #[test]
    fn goto_reads_every_form() {
        let len = 0x10000;
        assert_eq!(parse_goto("0x1A40", len), Ok(0x1A40));
        assert_eq!(parse_goto("0X1a40", len), Ok(0x1A40));
        assert_eq!(parse_goto("1A40h", len), Ok(0x1A40));
        assert_eq!(parse_goto(" 1a40H ", len), Ok(0x1A40));
        assert_eq!(parse_goto("6720", len), Ok(6720));
        assert_eq!(parse_goto("0", len), Ok(0));
        assert_eq!(parse_goto("50%", len), Ok(0x8000));
        assert_eq!(parse_goto("0%", len), Ok(0));
        assert_eq!(parse_goto("100%", len), Ok(len - 1));
        assert_eq!(parse_goto("12.5%", len), Ok(0x2000));
        assert_eq!(parse_goto("0xFFFF", len), Ok(0xFFFF));
        assert_eq!(parse_goto("0", 0), Ok(0));
        assert_eq!(parse_goto("50%", 0), Ok(0));
    }

    #[test]
    fn goto_refuses_what_is_not_an_offset() {
        let len = 0x10000;
        for typed in ["", "  ", "1A40", "0x", "h", "0xZZ", "-5", "abc", "%", "1.5"] {
            assert!(parse_goto(typed, len).is_err(), "{typed:?}");
        }
        assert!(parse_goto("101%", len).is_err());
        assert!(parse_goto("-1%", len).is_err());
        let past = parse_goto("0x10000", len).unwrap_err();
        assert!(past.contains("past the end"), "{past}");
        assert!(parse_goto("65536", len).is_err());
    }

    /// A file of `len` bytes, byte `i` being `i * 7 + i / 251` (so no two
    /// windows look alike).
    fn byte_at(i: u64) -> u8 {
        (i.wrapping_mul(7) ^ (i / 251)) as u8
    }

    fn big_file(name: &str, len: u64) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("pc_test_hex_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("big.bin");
        let data: Vec<u8> = (0..len).map(byte_at).collect();
        std::fs::write(&path, data).unwrap();
        (base, path)
    }

    fn data_of(path: &Path) -> HexData {
        let meta = std::fs::metadata(path).unwrap();
        HexData {
            source: HexSource::File {
                path: path.to_path_buf(),
                modified: meta.modified().ok(),
            },
            len: meta.len(),
            size: Some(meta.len()),
            cut: false,
        }
    }

    #[test]
    fn a_file_bigger_than_the_window_reads_where_the_view_is() {
        let len = WINDOW * 5 + 123;
        let (base, path) = big_file("window", len);
        let data = data_of(&path);
        for from in [0, len / 2, len - 100, WINDOW - 8, WINDOW * 3 + 4000] {
            let got = data.bytes(from, 256).unwrap();
            let want: Vec<u8> = (from..(from + 256).min(len)).map(byte_at).collect();
            assert_eq!(&got[..], &want[..], "from {from}");
        }
        // Past the end: nothing; at it, only what's there.
        assert!(data.bytes(len, 16).unwrap().is_empty());
        assert_eq!(data.bytes(len - 3, 16).unwrap().len(), 3);

        // Scrolling a row at a time within the window reads nothing more,
        // either way.
        data.bytes(len / 2, 512).unwrap();
        let reads = window_reads();
        for step in 0..64 {
            data.bytes(len / 2 + step * 16, 512).unwrap();
            data.bytes(len / 2 - step * 16, 512).unwrap();
        }
        assert_eq!(window_reads(), reads);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_changed_file_is_read_again() {
        let (base, path) = big_file("changed", 4096);
        let data = data_of(&path);
        assert_eq!(data.bytes(0, 4).unwrap()[..], [0, 7, 14, 21]);
        // Grown, as a log grows: a new size, so a new read.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(&mut file, b"tail").unwrap();
        drop(file);
        let reads = window_reads();
        let grown = data_of(&path);
        assert_eq!(grown.len, 4100);
        assert_eq!(&grown.bytes(4096, 16).unwrap()[..], b"tail");
        assert_eq!(window_reads(), reads + 1);
        // Rewritten in place, same size: a new modification time.
        std::fs::write(&path, vec![0xAB; 4100]).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
        drop(file);
        let rewritten = data_of(&path);
        assert_eq!(rewritten.bytes(0, 2).unwrap()[..], [0xAB, 0xAB]);
        // The old view's bytes aren't served for the new file.
        assert_eq!(window_reads(), reads + 2);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_buffer_is_sliced() {
        let data = HexData {
            source: HexSource::Buffer(Rc::new((0..=255).collect())),
            len: 256,
            size: None,
            cut: true,
        };
        assert_eq!(
            data.bytes(250, 16).unwrap()[..],
            [250, 251, 252, 253, 254, 255]
        );
        assert!(data.bytes(300, 16).unwrap().is_empty());
    }
}
