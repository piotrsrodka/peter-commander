//! Syntax colours for text on screen — the quick view's (F3) and the
//! editor's — worked out off the UI thread, each part coloured as it's
//! ready (the main loop redraws often while colours are pending). Only the
//! first screenful of a text near its top is worked out at once, so a file
//! just opened doesn't flash plain (see `at_once`).
//!
//! What a line is (comment, string, keyword…) is all that's kept, not a
//! colour: `ui` picks the colour for the palette in use, so switching it
//! needs nothing worked out again, and no syntect theme is needed at all.
//!
//! Both share one engine: a worker that parses from checkpoints. The
//! preview's text never changes, so its worker reads it whole; the
//! editor's changes with every key, so it's handed over a chunk at a time,
//! only the chunks there's work for (see `Highlight`).
//!
//! Without the `syntax` feature this is only the facade: nothing is ever
//! coloured, and nothing is pending.

use std::sync::Arc;

#[cfg(feature = "syntax")]
use std::collections::HashMap;

/// What a stretch of text is, as far as its colour goes. Anything else
/// (identifiers, operators, punctuation) is plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "syntax"), allow(dead_code))]
pub enum Category {
    Comment,
    String,
    /// Numbers, `true`/`null`, escapes in strings.
    Constant,
    /// Keywords and storage (`fn`, `let`, `class`), markup tags, headings.
    Keyword,
    /// Type names, and attribute names in markup.
    Type,
    Function,
}

/// One line's colours: where each coloured stretch starts and ends (in
/// characters, as the preview's and the editor's columns are), in order,
/// plain text left out.
pub type LineSpans = Vec<(u32, u32, Category)>;

/// The colours of a run of `CHUNK` lines (fewer at the end).
pub type Chunk = Arc<Vec<LineSpans>>;

/// Lines are worked out, kept and resumed in runs this long.
pub const CHUNK: usize = 256;

/// Lines longer than this (in bytes) are left plain: a minified file's one
/// line could keep the worker busy for seconds.
#[cfg(feature = "syntax")]
pub const LONG_LINE: usize = 16_000;

/// What there is of the colours of the lines on screen.
#[derive(Default)]
pub struct Visible {
    first_chunk: usize,
    chunks: Vec<Option<Chunk>>,
    /// Lines' colours from before the editor's last edit, or worked out at
    /// once as the job started, for the chunks whose colours haven't come
    /// yet (see `State::stale`).
    #[cfg(feature = "syntax")]
    stale: Option<Arc<HashMap<usize, LineSpans>>>,
}

impl Visible {
    /// What the character at `col` of line `line` is, if it's known yet
    /// and anything but plain.
    pub fn category(&self, line: usize, col: usize) -> Option<Category> {
        let spans = self.fresh(line);
        #[cfg(feature = "syntax")]
        let spans = spans.or_else(|| self.stale.as_ref()?.get(&line));
        category_at(spans?, col)
    }

    /// Line `line`'s colours, if its chunk's have come.
    fn fresh(&self, line: usize) -> Option<&LineSpans> {
        self.chunks
            .get((line / CHUNK).checked_sub(self.first_chunk)?)?
            .as_ref()?
            .get(line % CHUNK)
    }

    /// Whether any line on screen has its colours yet.
    #[cfg(all(test, feature = "syntax"))]
    pub fn any(&self) -> bool {
        self.chunks.iter().any(Option::is_some)
    }
}

/// What the character at `col` of a line coloured `spans` is, if
/// anything but plain.
pub fn category_at(spans: &LineSpans, col: usize) -> Option<Category> {
    let col = col as u32;
    let idx = spans.partition_point(|&(_, end, _)| end <= col);
    spans
        .get(idx)
        .filter(|&&(start, _, _)| start <= col)
        .map(|&(_, _, category)| category)
}

/// Whether the syntax highlighting can be had at all (the `syntax`
/// feature built in).
pub const AVAILABLE: bool = cfg!(feature = "syntax");

/// A diff's line, for `diff_colours`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffRow<'a> {
    /// A hunk's header (or a file's): what comes after it is parsed afresh
    /// on both sides, as what's between the hunks isn't there.
    Restart,
    /// Not code, and no break in it (`\ No newline at end of file`).
    Skip,
    /// A line of the file: on the old side (removed), the new (added), or
    /// both (context).
    Code { text: &'a str, old: bool, new: bool },
}

#[cfg(feature = "syntax")]
pub use engine::{Highlight, diff_colours, forget, is_pending, visible};

/// Without the feature: nothing coloured.
#[cfg(not(feature = "syntax"))]
pub fn diff_colours(
    _name: &str,
    _first_line: &str,
    _rows: &[DiffRow],
    _cancel: &std::sync::atomic::AtomicBool,
) -> Option<Vec<LineSpans>> {
    None
}

/// Without the feature: nothing coloured, ever.
#[cfg(not(feature = "syntax"))]
pub fn visible(_lines: &Arc<Vec<String>>, _name: &str, _first: usize, _last: usize) -> Visible {
    Visible::default()
}

#[cfg(not(feature = "syntax"))]
pub fn is_pending() -> bool {
    false
}

#[cfg(not(feature = "syntax"))]
pub fn forget() {}

/// The editor's colours, without the feature: none.
#[cfg(not(feature = "syntax"))]
#[derive(Default)]
pub struct Highlight {}

#[cfg(not(feature = "syntax"))]
impl Highlight {
    pub fn visible(
        &mut self,
        _lines: &[String],
        _name: &str,
        _first: usize,
        _last: usize,
    ) -> Visible {
        Visible::default()
    }

    pub fn edited(&mut self, _from: usize, _old_to: usize, _new_to: usize, _lines: usize) {}

    pub fn saved(&mut self, _lines: &[String]) {}

    pub fn is_pending(&self) -> bool {
        false
    }

    pub fn known(&self, _first: usize, _last: usize) -> Visible {
        Visible::default()
    }

    pub fn forget(&mut self) {}
}

#[cfg(feature = "syntax")]
mod engine {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

    use super::{CHUNK, Category, Chunk, LONG_LINE, LineSpans, Visible};

    /// How many lines past the bottom of the screen are worked out ahead,
    /// so scrolling on finds them coloured already.
    const AHEAD: usize = CHUNK;

    /// How many chunks' colours are kept: those farthest from the screen go
    /// first, and are worked out again from their checkpoint if needed.
    const KEPT_CHUNKS: usize = 64;

    /// The bundled syntaxes, loaded once, by the first that needs them (a
    /// worker, or `at_once` on the UI thread: under a millisecond in a
    /// release build — syntect compiles each syntax's regexes lazily).
    fn syntaxes() -> &'static SyntaxSet {
        static SET: OnceLock<SyntaxSet> = OnceLock::new();
        SET.get_or_init(SyntaxSet::load_defaults_newlines)
    }

    /// The syntax for a file called `name` (just the name: for a
    /// compressed file, what it unpacks to) whose first line is
    /// `first_line`: by its whole name (`Makefile`), its extension, or a
    /// first line such as `#!/bin/bash`. Plain text is none.
    pub fn detect<'a>(
        set: &'a SyntaxSet,
        name: &str,
        first_line: &str,
    ) -> Option<&'a SyntaxReference> {
        let extension = Path::new(name).extension().and_then(|ext| ext.to_str());
        set.find_syntax_by_extension(name)
            .or_else(|| alias(name, extension).and_then(|ext| set.find_syntax_by_extension(ext)))
            .or_else(|| set.find_syntax_by_extension(name.trim_start_matches('.')))
            .or_else(|| extension.and_then(|ext| set.find_syntax_by_extension(ext)))
            .or_else(|| set.find_syntax_by_first_line(first_line))
            .filter(|syntax| syntax.name != "Plain Text")
    }

    /// Whole file names the bundled syntaxes don't know, and the extension
    /// of a known syntax close enough to colour them.
    const NAME_ALIASES: &[(&str, &str)] = &[
        ("PKGBUILD", "sh"),
        ("APKBUILD", "sh"),
        (".zshrc", "sh"),
        (".zshenv", "sh"),
        (".zprofile", "sh"),
        (".zlogin", "sh"),
        (".envrc", "sh"),
        (".env", "sh"),
        (".gitignore", "sh"),
        (".dockerignore", "sh"),
        (".gitattributes", "sh"),
        ("Dockerfile", "sh"),
        ("Containerfile", "sh"),
        ("CMakeLists.txt", "sh"),
        ("justfile", "make"),
        ("Justfile", "make"),
        (".gitconfig", "properties"),
        (".editorconfig", "properties"),
        ("BUILD.bazel", "py"),
        ("WORKSPACE", "py"),
    ];

    /// Extensions (in lower case) the bundled syntaxes don't know, and the
    /// extension of a known syntax close enough to colour them: keywords
    /// may be missed, but strings, comments and numbers come out right.
    const EXTENSION_ALIASES: &[(&str, &str)] = &[
        // JavaScript's relatives.
        ("ts", "js"),
        ("tsx", "js"),
        ("mts", "js"),
        ("cts", "js"),
        ("jsx", "js"),
        ("mjs", "js"),
        ("cjs", "js"),
        // Markup with embedded code: HTML colours its <script> and <style>.
        ("vue", "html"),
        ("svelte", "html"),
        ("astro", "html"),
        ("cshtml", "html"),
        ("razor", "html"),
        ("hbs", "html"),
        ("handlebars", "html"),
        ("mustache", "html"),
        ("njk", "html"),
        ("ejs", "html"),
        ("liquid", "html"),
        ("twig", "html"),
        // XML in other clothes.
        ("csproj", "xml"),
        ("fsproj", "xml"),
        ("vbproj", "xml"),
        ("props", "xml"),
        ("targets", "xml"),
        ("nuspec", "xml"),
        ("xaml", "xml"),
        ("axaml", "xml"),
        ("resx", "xml"),
        ("config", "xml"),
        ("manifest", "xml"),
        ("plist", "xml"),
        ("xul", "xml"),
        ("wsdl", "xml"),
        ("kml", "xml"),
        ("gpx", "xml"),
        ("xsl", "xml"),
        // JSON with a different name.
        ("json5", "json"),
        ("jsonc", "json"),
        ("jsonl", "json"),
        ("ndjson", "json"),
        ("geojson", "json"),
        ("webmanifest", "json"),
        ("ipynb", "json"),
        ("har", "json"),
        // key = value files, [sections] included.
        ("toml", "properties"),
        ("ini", "properties"),
        ("cfg", "properties"),
        ("conf", "properties"),
        ("desktop", "properties"),
        ("service", "properties"),
        ("timer", "properties"),
        ("socket", "properties"),
        ("mount", "properties"),
        // Stylesheets.
        ("scss", "css"),
        ("less", "css"),
        ("pcss", "css"),
        // C-like.
        ("cu", "cpp"),
        ("cuh", "cpp"),
        ("ino", "cpp"),
        ("glsl", "cpp"),
        ("vert", "cpp"),
        ("frag", "cpp"),
        ("hlsl", "cpp"),
        ("kt", "java"),
        ("kts", "java"),
        ("dart", "java"),
        ("swift", "java"),
        ("zig", "rs"),
        ("ron", "rs"),
        // F# is a child of OCaml.
        ("fs", "ml"),
        ("fsi", "ml"),
        ("fsx", "ml"),
        // Shell-like.
        ("ps1", "sh"),
        ("psm1", "sh"),
        ("dockerfile", "sh"),
        ("cmake", "sh"),
        ("ebuild", "sh"),
        ("env", "sh"),
        // Python-like.
        ("bzl", "py"),
        ("star", "py"),
        ("gd", "py"),
        ("nim", "py"),
        ("jl", "py"),
        // Ruby-like.
        ("ex", "rb"),
        ("exs", "rb"),
        ("cr", "rb"),
        // Lisps.
        ("rkt", "lisp"),
        ("fnl", "lisp"),
        ("cljs", "clj"),
        ("cljc", "clj"),
        ("edn", "clj"),
        // Others.
        ("mdx", "md"),
        ("qmd", "md"),
        ("rmd", "md"),
        ("psql", "sql"),
        ("pgsql", "sql"),
        ("mysql", "sql"),
        ("just", "make"),
    ];

    /// The extension of a known syntax that a file the bundled syntaxes
    /// don't recognise can borrow: by its whole name, else its extension.
    fn alias(name: &str, extension: Option<&str>) -> Option<&'static str> {
        let by_name = NAME_ALIASES.iter().find(|(alias, _)| *alias == name);
        let by_extension = || {
            let extension = extension?.to_ascii_lowercase();
            EXTENSION_ALIASES
                .iter()
                .find(|(alias, _)| *alias == extension)
        };
        by_name.or_else(by_extension).map(|(_, target)| *target)
    }

    /// Scope prefixes and what they make a stretch of text; the first that
    /// fits the innermost scope it fits wins, and `None` keeps it plain
    /// (operators are keywords to syntect, but colouring every `=` and `+`
    /// is only noise).
    fn rules() -> &'static [(Scope, Option<Category>)] {
        static RULES: OnceLock<Vec<(Scope, Option<Category>)>> = OnceLock::new();
        RULES.get_or_init(|| {
            use Category::*;
            [
                ("keyword.operator", None),
                ("constant", Some(Constant)),
                ("string", Some(String)),
                ("markup.raw", Some(String)),
                ("keyword", Some(Keyword)),
                ("storage", Some(Keyword)),
                ("variable.language", Some(Keyword)),
                ("entity.name.tag", Some(Keyword)),
                ("markup.heading", Some(Keyword)),
                ("entity.name.function", Some(Function)),
                ("support.function", Some(Function)),
                ("variable.function", Some(Function)),
                ("entity.name.type", Some(Type)),
                ("entity.name.class", Some(Type)),
                ("entity.name.struct", Some(Type)),
                ("entity.name.enum", Some(Type)),
                ("entity.name.trait", Some(Type)),
                ("entity.name.interface", Some(Type)),
                ("entity.other.inherited-class", Some(Type)),
                ("entity.other.attribute-name", Some(Type)),
                ("support.type", Some(Type)),
                ("support.class", Some(Type)),
            ]
            .into_iter()
            .filter_map(|(prefix, category)| Some((Scope::new(prefix).ok()?, category)))
            .collect()
        })
    }

    fn comment_scope() -> Scope {
        static COMMENT: OnceLock<Option<Scope>> = OnceLock::new();
        COMMENT
            .get_or_init(|| Scope::new("comment").ok())
            .unwrap_or_default()
    }

    /// What text under the scopes `stack` (outermost first) is. A comment
    /// is one through and through (its `//` is punctuation, its `TODO`
    /// maybe a keyword); otherwise the innermost scope a rule fits says.
    pub fn categorize(stack: &[Scope]) -> Option<Category> {
        let comment = comment_scope();
        if stack.iter().any(|scope| comment.is_prefix_of(*scope)) {
            return Some(Category::Comment);
        }
        for scope in stack.iter().rev() {
            if let Some((_, category)) = rules()
                .iter()
                .find(|(prefix, _)| prefix.is_prefix_of(*scope))
            {
                return *category;
            }
        }
        None
    }

    /// Where parsing stands between two lines; `None` once syntect has
    /// failed on one, after which the rest stays plain.
    pub type Checkpoint = Option<(ParseState, ScopeStack)>;

    pub fn start(syntax: &SyntaxReference) -> Checkpoint {
        Some((ParseState::new(syntax), ScopeStack::new()))
    }

    /// Parses `line`, moving `at` past it, and — if `record` — returns its
    /// colours. A line longer than `LONG_LINE` isn't parsed: it's left
    /// plain, and the state carries on as it was before it, as if it wasn't
    /// there (such a line is mostly data — a minified script, base64 —
    /// which closes what it opens; resetting would break the nesting of
    /// everything after it instead).
    pub fn step(set: &SyntaxSet, at: &mut Checkpoint, line: &str, record: bool) -> LineSpans {
        if line.len() > LONG_LINE {
            return Vec::new();
        }
        let Some((state, stack)) = at.as_mut() else {
            return Vec::new();
        };
        // The bundled syntaxes are the "newlines" ones: each line with its
        // end.
        let mut text = String::with_capacity(line.len() + 1);
        text.push_str(line);
        text.push('\n');
        let Ok(ops) = state.parse_line(&text, set) else {
            *at = None;
            return Vec::new();
        };
        let mut bytes: Vec<(usize, usize, Category)> = Vec::new();
        let mut from = 0;
        for (offset, op) in &ops {
            let offset = (*offset).min(line.len());
            if record && offset > from {
                push(&mut bytes, from, offset, categorize(stack.as_slice()));
            }
            from = from.max(offset);
            if stack.apply(op).is_err() {
                *at = None;
                return Vec::new();
            }
        }
        if record && line.len() > from {
            push(&mut bytes, from, line.len(), categorize(stack.as_slice()));
        }
        if !record {
            return Vec::new();
        }
        to_chars(line, &bytes)
    }

    /// Adds a coloured stretch (plain ones left out), joined to the one
    /// before when it's the same and they touch.
    fn push(
        spans: &mut Vec<(usize, usize, Category)>,
        from: usize,
        to: usize,
        category: Option<Category>,
    ) {
        let Some(category) = category else { return };
        match spans.last_mut() {
            Some(last) if last.1 == from && last.2 == category => last.1 = to,
            _ => spans.push((from, to, category)),
        }
    }

    /// Byte offsets (syntect's) as character columns (the preview's).
    fn to_chars(line: &str, bytes: &[(usize, usize, Category)]) -> LineSpans {
        if line.is_ascii() {
            return bytes
                .iter()
                .map(|&(from, to, category)| (from as u32, to as u32, category))
                .collect();
        }
        let col = |byte: usize| line[..byte].chars().count() as u32;
        bytes
            .iter()
            .filter(|&&(from, to, _)| line.is_char_boundary(from) && line.is_char_boundary(to))
            .map(|&(from, to, category)| (col(from), col(to), category))
            .collect()
    }

    /// What the UI and the worker share.
    struct Shared {
        state: Mutex<State>,
        wake: Condvar,
        /// Set when the job is dropped: the worker stops at the next line.
        cancel: AtomicBool,
        /// Counts the edits: the worker, mid-chunk, sees it move and only
        /// then takes the lock to ask whether an edit reached its chunk.
        epoch: AtomicU64,
    }

    #[derive(Default)]
    struct State {
        /// The chunks wanted now: those on screen and just after.
        wanted: (usize, usize),
        done: HashMap<usize, Chunk>,
        /// No colours are coming: no syntax for it, or the worker has
        /// ended.
        finished: bool,
        /// The text's length in lines (the editor's changes with edits).
        lines: usize,
        /// Where parsing stood at the start of each chunk, as far as it's
        /// been reached. Kept here rather than by the worker, so an edit
        /// can drop the ones past it.
        checkpoints: Vec<Checkpoint>,
        /// An edit inside this chunk that kept the line count: the
        /// checkpoints after it are likely still right, which is known once
        /// the chunk is parsed again and ends as it did. Till then they
        /// aren't resumed from, and the chunks after it count as still to
        /// come (their colours shown meanwhile, as they're most likely
        /// right).
        recheck: Option<usize>,
        /// The chunk the worker is parsing, and whether an edit has
        /// reached it since it started: its work is then thrown away.
        parsing: Option<(usize, bool)>,
        /// The editor's text, as handed over: the lines of the chunks the
        /// worker is to parse next (a line too long to colour as `None`).
        /// Each goes once it's parsed.
        fed: HashMap<usize, Arc<Vec<Option<String>>>>,
        /// The editor's: lines `first..=last` were on screen last.
        shown: (usize, usize),
        /// The colours the lines on screen had before the editor's last
        /// edit, moved to where those lines are now — or, as the job
        /// starts, those worked out at once (see `at_once`). Shown for a
        /// chunk whose colours haven't come yet, so the screen doesn't flash
        /// plain at every key, nor as a file opens; dropped once all on
        /// screen is coloured.
        stale: Option<Arc<HashMap<usize, LineSpans>>>,
    }

    impl State {
        fn chunks(&self) -> usize {
            self.lines.div_ceil(CHUNK)
        }

        /// How many checkpoints can be resumed from.
        fn resumable(&self) -> usize {
            let len = self.checkpoints.len();
            self.recheck.map_or(len, |chunk| len.min(chunk + 1))
        }

        /// Whether `chunk` is still to be worked out.
        fn is_missing(&self, chunk: usize) -> bool {
            !self.done.contains_key(&chunk) || self.recheck.is_some_and(|edited| chunk > edited)
        }

        /// The wanted chunks still to be worked out, first to last.
        fn missing(&self) -> impl DoubleEndedIterator<Item = usize> + '_ {
            let (lo, hi) = self.wanted;
            let chunks = self.chunks();
            (lo..=hi.min(chunks.saturating_sub(1)))
                .filter(move |&chunk| chunk < chunks && self.is_missing(chunk))
        }

        fn pending(&self) -> bool {
            !self.finished && self.missing().next().is_some()
        }

        /// The chunk to parse next: the first wanted one still missing, or
        /// the one after the last checkpoint on the way to it.
        fn next_chunk(&self) -> Option<usize> {
            let target = self.missing().next()?;
            Some(target.min(self.resumable().checked_sub(1)?))
        }

        /// The chunks the worker will parse, in order, to colour all that's
        /// wanted: from the next one to the last wanted one still missing,
        /// leaving out those it can skip (coloured, with a checkpoint
        /// after them).
        fn to_parse(&self) -> Vec<usize> {
            // Before the worker has made its first checkpoint, it's to
            // start at the top.
            let from = if self.checkpoints.is_empty() {
                Some(0)
            } else {
                self.next_chunk()
            };
            let (Some(from), Some(last), false) = (from, self.missing().next_back(), self.finished)
            else {
                return Vec::new();
            };
            // Till the edited chunk is parsed again, nothing after it: it
            // most likely ends as it did, and then that's all there is to
            // do.
            let last = self.recheck.map_or(last, |edited| last.min(edited));
            let resumable = self.resumable();
            (from..=last)
                .filter(|&chunk| chunk + 1 >= resumable || self.is_missing(chunk))
                .collect()
        }

        /// The colours of chunks `lo..=hi` there are so far.
        fn visible(&self, lo: usize, hi: usize) -> Visible {
            Visible {
                first_chunk: lo,
                chunks: (lo..=hi)
                    .map(|chunk| self.done.get(&chunk).cloned())
                    .collect(),
                stale: self.stale.clone(),
            }
        }

        /// Line `line`'s colours as shown now: its chunk's, else from
        /// before the last edit.
        fn shown_spans(&self, line: usize) -> Option<LineSpans> {
            let fresh = self
                .done
                .get(&(line / CHUNK))
                .and_then(|chunk| chunk.get(line % CHUNK));
            fresh.or_else(|| self.stale.as_ref()?.get(&line)).cloned()
        }
    }

    impl Shared {
        fn lock(&self) -> std::sync::MutexGuard<'_, State> {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }
    }

    /// Marks the job finished however the worker ends (a panic included),
    /// so the UI stops waiting for it.
    struct FinishOnDrop(Arc<Shared>);

    impl Drop for FinishOnDrop {
        fn drop(&mut self) {
            self.0.lock().finished = true;
        }
    }

    /// The colours being worked out for one text: the UI's side.
    pub struct Job {
        /// The preview's text, held so another can't come at the same
        /// address: which text is the job's is told by the pointer. The
        /// preview's caches make a new one exactly when a file changes (its
        /// path, modification time or size: see `preview::read_file`).
        /// `None` for the editor's, handed over a chunk at a time.
        lines: Option<Arc<Vec<String>>>,
        name: String,
        /// The first line the syntax was told by (if the name didn't tell).
        first_line: String,
        shared: Arc<Shared>,
    }

    impl Job {
        /// Starts working out the colours of a text of `count` lines,
        /// called `name`, its first line `first_line`: all of it in `whole`
        /// (the preview's), or else handed over as needed (the editor's).
        /// `screen`: the colours of the lines on screen worked out already
        /// (see `at_once`), shown till the worker's come.
        fn spawn(
            whole: Option<&Arc<Vec<String>>>,
            count: usize,
            name: &str,
            first_line: &str,
            screen: Option<Arc<HashMap<usize, LineSpans>>>,
        ) -> Job {
            let shared = Arc::new(Shared {
                state: Mutex::new(State {
                    lines: count,
                    stale: screen,
                    ..State::default()
                }),
                wake: Condvar::new(),
                cancel: AtomicBool::new(false),
                epoch: AtomicU64::new(0),
            });
            let text = whole.cloned();
            let (from, first, worker) = (
                name.to_string(),
                first_line.to_string(),
                Arc::clone(&shared),
            );
            let spawned = std::thread::Builder::new()
                .name("syntax".into())
                .spawn(move || work(&worker, text, &from, &first));
            if spawned.is_err() {
                shared.lock().finished = true;
            }
            Job {
                lines: whole.cloned(),
                name: name.to_string(),
                first_line: first_line.to_string(),
                shared,
            }
        }

        fn is_of(&self, lines: &Arc<Vec<String>>, name: &str) -> bool {
            self.lines
                .as_ref()
                .is_some_and(|own| Arc::ptr_eq(own, lines))
                && self.name == name
        }

        /// Asks for the chunks of lines `first..=last` and a little more
        /// to be worked out; the state, to say what there is of them.
        fn want(&self, first: usize, last: usize) -> std::sync::MutexGuard<'_, State> {
            let wanted = (first / CHUNK, (last + AHEAD) / CHUNK);
            let mut state = self.shared.lock();
            if state.wanted != wanted {
                state.wanted = wanted;
                self.shared.wake.notify_all();
            }
            state
        }

        fn is_pending(&self) -> bool {
            self.shared.lock().pending()
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            self.shared.cancel.store(true, Ordering::Relaxed);
            // Taken so the worker can't miss it between checking and
            // waiting.
            let _state = self.shared.lock();
            self.shared.wake.notify_all();
        }
    }

    /// The lines of one chunk, as the worker gets them.
    enum Text {
        /// The preview's whole text, and the chunk's range in it.
        Whole(Arc<Vec<String>>, std::ops::Range<usize>),
        /// Handed over by the editor.
        Fed(Arc<Vec<Option<String>>>),
    }

    impl Text {
        /// The lines, a line too long to colour (left out of what the
        /// editor hands over) as `None`.
        fn lines(&self) -> Vec<Option<&str>> {
            match self {
                Text::Whole(lines, range) => lines[range.clone()]
                    .iter()
                    .map(|line| Some(line.as_str()))
                    .collect(),
                Text::Fed(lines) => lines.iter().map(Option::as_deref).collect(),
            }
        }
    }

    /// The worker: waits for chunks to be wanted, and works each out from
    /// the nearest checkpoint before it. Checkpoints (where parsing stood
    /// at each chunk's start) are kept for every chunk reached; colours
    /// only for the chunks near the screen. With `whole` it reads the text
    /// there; without, it waits for the editor to hand each chunk over.
    fn work(shared: &Arc<Shared>, whole: Option<Arc<Vec<String>>>, name: &str, first_line: &str) {
        let _finish = FinishOnDrop(Arc::clone(shared));
        let set = syntaxes();
        let Some(syntax) = detect(set, name, first_line) else {
            return;
        };
        shared.lock().checkpoints.push(start(syntax));
        'chunks: loop {
            let (chunk, mut at, record, text, mut epoch) = {
                let mut state = shared.lock();
                loop {
                    if shared.cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(chunk) = state.next_chunk() {
                        let text = match &whole {
                            Some(lines) => Some(Text::Whole(
                                Arc::clone(lines),
                                chunk * CHUNK..((chunk + 1) * CHUNK).min(lines.len()),
                            )),
                            None => state.fed.get(&chunk).cloned().map(Text::Fed),
                        };
                        if let Some(text) = text {
                            state.parsing = Some((chunk, false));
                            let (lo, hi) = state.wanted;
                            break (
                                chunk,
                                state.checkpoints[chunk].clone(),
                                (lo..=hi).contains(&chunk),
                                text,
                                shared.epoch.load(Ordering::Relaxed),
                            );
                        }
                    } else {
                        // All that's wanted is coloured afresh.
                        state.stale = None;
                    }
                    state = shared
                        .wake
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };
            let lines = text.lines();
            let mut spans = Vec::with_capacity(if record { lines.len() } else { 0 });
            for line in lines {
                if shared.cancel.load(Ordering::Relaxed) {
                    return;
                }
                let now = shared.epoch.load(Ordering::Relaxed);
                if now != epoch {
                    if shared.lock().parsing.is_none_or(|(_, hit)| hit) {
                        continue 'chunks;
                    }
                    epoch = now;
                }
                let line_spans = match line {
                    Some(line) => step(set, &mut at, line, record),
                    None => Vec::new(),
                };
                if record {
                    spans.push(line_spans);
                }
            }
            let mut state = shared.lock();
            // Kept only if no edit has reached the chunk meanwhile.
            if state.parsing.take().is_none_or(|(_, hit)| hit) {
                continue;
            }
            state.fed.remove(&chunk);
            if state.recheck == Some(chunk) {
                state.recheck = None;
                if state.checkpoints.get(chunk + 1) != Some(&at) {
                    // The edit changed how the chunk ends (opened a
                    // comment, say): everything after it is to be worked
                    // out again.
                    state.checkpoints.truncate(chunk + 1);
                    state.done.retain(|&done, _| done <= chunk);
                }
            }
            if state.checkpoints.len() == chunk + 1 {
                state.checkpoints.push(at);
            }
            if record {
                state.done.insert(chunk, Arc::new(spans));
                evict(&mut state);
            }
        }
    }

    /// Drops the colours of the chunks farthest from those wanted, past
    /// `KEPT_CHUNKS`.
    fn evict(state: &mut State) {
        let (lo, hi) = state.wanted;
        while state.done.len() > KEPT_CHUNKS {
            let distance = |chunk: usize| lo.saturating_sub(chunk) + chunk.saturating_sub(hi);
            let Some(&farthest) = state.done.keys().max_by_key(|&&chunk| distance(chunk)) else {
                break;
            };
            state.done.remove(&farthest);
        }
    }

    /// How far down the text the lines on screen may reach, and how many
    /// bytes may lead up to their end, for their colours to be worked out
    /// at once, on the UI thread, as a job starts — so a file just opened
    /// (F3, F4, back from the editor) shows coloured from its first frame,
    /// not plain for a moment. Bounded by work, not time: in a release
    /// build a screenful of Rust takes 2–3 ms, the slowest grammars (C#)
    /// about 3 ms a KiB — more the first time a language is met in a
    /// session, while syntect compiles its regexes. Past that, or further
    /// down, the worker alone does it.
    const AT_ONCE_LINES: usize = 120;
    const AT_ONCE_BYTES: usize = 6 * 1024;

    /// The colours of lines `first..=last` of `lines` (of a file called
    /// `name`), parsed from the top here and now — if they're near enough
    /// to it (see `AT_ONCE_LINES`) and the text has a syntax at all.
    fn at_once(
        lines: &[String],
        name: &str,
        first: usize,
        last: usize,
    ) -> Option<Arc<HashMap<usize, LineSpans>>> {
        let last = last.min(lines.len().checked_sub(1)?);
        if last >= AT_ONCE_LINES || first > last {
            return None;
        }
        let upto = &lines[..=last];
        if upto.iter().map(String::len).sum::<usize>() > AT_ONCE_BYTES {
            return None;
        }
        let set = syntaxes();
        let syntax = detect(set, name, lines.first().map_or("", String::as_str))?;
        let mut at = start(syntax);
        let mut screen = HashMap::new();
        for (idx, line) in upto.iter().enumerate() {
            let spans = step(set, &mut at, line, idx >= first);
            if idx >= first {
                screen.insert(idx, spans);
            }
        }
        Some(Arc::new(screen))
    }

    thread_local! {
        /// The text whose colours are being worked out: only ever the one
        /// the preview last showed. Another replaces it, which stops the
        /// worker.
        static JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
    }

    /// The colours there are so far of lines `first..=last` of `lines`
    /// (the text of the file called `name`), asking for those and a little
    /// more to be worked out — starting it, for a text not seen before.
    pub fn visible(lines: &Arc<Vec<String>>, name: &str, first: usize, last: usize) -> Visible {
        JOB.with(|cell| {
            let mut slot = cell.borrow_mut();
            if !slot.as_ref().is_some_and(|job| job.is_of(lines, name)) {
                // The old one dropped first, which stops its worker.
                *slot = None;
                let first_line = lines.first().map_or("", String::as_str);
                let screen = at_once(lines, name, first, last);
                *slot = Some(Job::spawn(
                    Some(lines),
                    lines.len(),
                    name,
                    first_line,
                    screen,
                ));
            }
            let Some(job) = slot.as_ref() else {
                return Visible::default();
            };
            job.want(first, last).visible(first / CHUNK, last / CHUNK)
        })
    }

    /// The colours of a diff's `rows` (of a file called `name`, whose
    /// first line is `first_line` if the diff has it), one per row, empty
    /// for all but code: each side of the file parsed on its own — the
    /// new one through context and added lines, the old one through
    /// context and removed lines — so a line is coloured as it reads in its
    /// own file. `None` with no syntax for it, or once `cancel` is set.
    pub fn diff_colours(
        name: &str,
        first_line: &str,
        rows: &[super::DiffRow],
        cancel: &AtomicBool,
    ) -> Option<Vec<LineSpans>> {
        use super::DiffRow;
        let set = syntaxes();
        let syntax = detect(set, name, first_line)?;
        let (mut old, mut new) = (start(syntax), start(syntax));
        let mut colours = Vec::with_capacity(rows.len());
        for row in rows {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            colours.push(match *row {
                DiffRow::Restart => {
                    (old, new) = (start(syntax), start(syntax));
                    Vec::new()
                }
                DiffRow::Skip => Vec::new(),
                DiffRow::Code {
                    text,
                    old: on_old,
                    new: on_new,
                } => {
                    let mut spans = Vec::new();
                    if on_new {
                        spans = step(set, &mut new, text, true);
                    }
                    if on_old {
                        let old_spans = step(set, &mut old, text, !on_new);
                        if !on_new {
                            spans = old_spans;
                        }
                    }
                    spans
                }
            });
        }
        Some(colours)
    }

    /// Whether colours for what's on screen are still coming: the main
    /// loop then redraws more often, to show them once they're there.
    pub fn is_pending() -> bool {
        JOB.with(|cell| cell.borrow().as_ref().is_some_and(Job::is_pending))
    }

    /// Stops working out colours: the preview shows something else now.
    pub fn forget() {
        JOB.with(|cell| *cell.borrow_mut() = None);
    }

    /// How many chunks of the editor's text are handed to the worker
    /// ahead of it at most: a long way to go (the end of a big file, just
    /// opened) is handed over a part at a time, frame by frame, rather
    /// than the whole text copied at once.
    const FED_CHUNKS: usize = 32;

    /// The editor's colours. Its text changes with every key, so the
    /// worker can't hold it the way it holds the preview's: instead, at
    /// each frame the editor hands over copies of just the chunks there's
    /// work for (usually the one being typed in), and each edit tells
    /// which lines changed, so only the colours from that chunk on are
    /// worked out again (see `edited`). Typing in a big file then costs a
    /// chunk's copy and parse per key, never the whole text's.
    ///
    /// Owned by the editor, so its worker stops when the editor closes.
    /// Started by the first frame that wants colours, never before (an
    /// editor is made for other things too, like the preview's find).
    #[derive(Default)]
    pub struct Highlight {
        job: Option<Job>,
    }

    impl Highlight {
        /// The colours there are so far of lines `first..=last` of `lines`
        /// (the editor's text, of the file called `name`), asking for
        /// them, and handing over what the worker needs for that. Another
        /// name (Save As, or a first save) starts afresh: it may be
        /// another language.
        pub fn visible(
            &mut self,
            lines: &[String],
            name: &str,
            first: usize,
            last: usize,
        ) -> Visible {
            if !self.job.as_ref().is_some_and(|job| job.name == name) {
                self.job = None;
                let first_line = lines.first().map_or("", String::as_str);
                let screen = at_once(lines, name, first, last);
                self.job = Some(Job::spawn(None, lines.len(), name, first_line, screen));
            }
            let Some(job) = &self.job else {
                return Visible::default();
            };
            let mut state = job.want(first, last);
            state.shown = (first, last);
            if feed(&mut state, lines) {
                job.shared.wake.notify_all();
            }
            state.visible(first / CHUNK, last / CHUNK)
        }

        /// The text was saved: if its first line is now another one that
        /// could tell the language (`#!/bin/bash` typed into a file with no
        /// extension), the colours start afresh. Any other save keeps them,
        /// so Ctrl+S never makes the screen go plain.
        pub fn saved(&mut self, lines: &[String]) {
            let first_line = lines.first().map_or("", String::as_str);
            let telling = |line: &str| {
                line.starts_with("#!") || line.starts_with("<?") || line.contains("-*-")
            };
            if self.job.as_ref().is_some_and(|job| {
                job.first_line != first_line && (telling(&job.first_line) || telling(first_line))
            }) {
                self.job = None;
            }
        }

        /// Lines `from..=old_to` of the text were replaced by what's now
        /// lines `from..=new_to`, and the text is `lines` lines long: the
        /// colours from `from`'s chunk on are to be worked out again — or,
        /// for an edit inside one chunk that kept the line count (any
        /// letter typed), maybe only that chunk's.
        pub fn edited(&mut self, from: usize, old_to: usize, new_to: usize, lines: usize) {
            let Some(job) = &self.job else {
                return;
            };
            let mut state = job.shared.lock();
            keep_stale(&mut state, from, old_to, new_to);
            let edited = from / CHUNK;
            let shifted = old_to != new_to || state.lines != lines;
            state.lines = lines;
            let soft = !shifted
                && new_to / CHUNK == edited
                && state.recheck.is_none_or(|chunk| chunk == edited);
            let from_chunk = if soft {
                state.done.remove(&edited);
                if state.checkpoints.len() > edited + 1 {
                    state.recheck = Some(edited);
                }
                edited
            } else {
                let from_chunk = state
                    .recheck
                    .take()
                    .map_or(edited, |chunk| chunk.min(edited));
                // The checkpoint at the start of `from_chunk` is still
                // right: nothing before it changed.
                state.checkpoints.truncate(from_chunk + 1);
                state.done.retain(|&chunk, _| chunk < from_chunk);
                from_chunk
            };
            // The lines handed over that changed: all after the edit, if
            // it moved them.
            let changed_to = if shifted { usize::MAX } else { new_to / CHUNK };
            state
                .fed
                .retain(|&chunk, _| chunk < edited || chunk > changed_to);
            if let Some((chunk, hit)) = &mut state.parsing
                && *chunk >= from_chunk
            {
                *hit = true;
            }
            job.shared.epoch.fetch_add(1, Ordering::Relaxed);
            job.shared.wake.notify_all();
        }

        /// Whether colours for what's on screen are still coming.
        pub fn is_pending(&self) -> bool {
            self.job.as_ref().is_some_and(Job::is_pending)
        }

        /// The colours already worked out of lines `first..=last`, without
        /// asking for any more (the editor's bracket matching looks past
        /// the screen, and mustn't make the worker parse all that).
        pub fn known(&self, first: usize, last: usize) -> Visible {
            let Some(job) = &self.job else {
                return Visible::default();
            };
            job.shared.lock().visible(first / CHUNK, last / CHUNK)
        }

        /// Stops working out colours (the setting turned off).
        pub fn forget(&mut self) {
            self.job = None;
        }
    }

    /// Hands the worker copies of the chunks it's to parse next that it
    /// hasn't got (at most `FED_CHUNKS` ahead), and drops those it no
    /// longer needs. Whether anything new was handed over.
    fn feed(state: &mut State, lines: &[String]) -> bool {
        let wanted = state.to_parse();
        state.fed.retain(|chunk, _| wanted.contains(chunk));
        let mut fed = false;
        for chunk in wanted {
            if state.fed.len() >= FED_CHUNKS {
                break;
            }
            if state.fed.contains_key(&chunk) {
                continue;
            }
            let end = ((chunk + 1) * CHUNK).min(lines.len());
            let Some(chunk_lines) = lines.get(chunk * CHUNK..end) else {
                break;
            };
            // A line too long to colour isn't copied at all: the editor
            // takes files with megabytes on one line.
            let copy = chunk_lines
                .iter()
                .map(|line| (line.len() <= LONG_LINE).then(|| line.clone()))
                .collect();
            state.fed.insert(chunk, Arc::new(copy));
            fed = true;
        }
        fed
    }

    /// Before an edit replacing lines `from..=old_to` with `from..=new_to`
    /// is applied to the colours: keeps the colours of what's on screen,
    /// moved to where those lines are after it, to show until the new ones
    /// come. The edited line keeps its old colours (mostly still right for
    /// a letter typed); lines it gained stay plain till then.
    fn keep_stale(state: &mut State, from: usize, old_to: usize, new_to: usize) {
        let (first, last) = state.shown;
        // A screenful more, for the view moved by the edit (a line added
        // at the bottom scrolls it on; lines taken away bring more up).
        let more = new_to.abs_diff(old_to).min(last.saturating_sub(first)) + 1;
        let mut stale = HashMap::new();
        for line in first..=last.saturating_add(more) {
            let old = if line < from {
                line
            } else if line == from {
                from
            } else if line <= new_to {
                continue;
            } else {
                line - new_to + old_to
            };
            if let Some(spans) = state.shown_spans(old) {
                stale.insert(line, spans);
            }
        }
        state.stale = Some(Arc::new(stale));
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn syntax_for(name: &str, first: &str) -> Option<String> {
            detect(syntaxes(), name, first).map(|syntax| syntax.name.clone())
        }

        #[test]
        fn syntaxes_are_found_by_name_extension_and_first_line() {
            assert_eq!(syntax_for("main.rs", "").as_deref(), Some("Rust"));
            assert_eq!(syntax_for("data.json", "").as_deref(), Some("JSON"));
            assert_eq!(syntax_for("Makefile", "").as_deref(), Some("Makefile"));
            assert_eq!(
                syntax_for("run", "#!/bin/bash").as_deref(),
                Some("Bourne Again Shell (bash)")
            );
            assert_eq!(syntax_for("notes.txt", ""), None);
            assert_eq!(syntax_for("README", "hello"), None);
            assert_eq!(syntax_for("x.unknownext", "plain"), None);
        }

        #[test]
        fn similar_languages_borrow_a_known_syntax() {
            assert_eq!(syntax_for("app.ts", "").as_deref(), Some("JavaScript"));
            assert_eq!(syntax_for("App.Vue", "").as_deref(), Some("HTML"));
            assert_eq!(
                syntax_for("Cargo.toml", "").as_deref(),
                Some("Java Properties")
            );
            assert_eq!(syntax_for("App.csproj", "").as_deref(), Some("XML"));
            assert_eq!(syntax_for("Program.fs", "").as_deref(), Some("OCaml"));
            assert_eq!(
                syntax_for("PKGBUILD", "").as_deref(),
                Some("Bourne Again Shell (bash)")
            );
            assert_eq!(
                syntax_for("CMakeLists.txt", "").as_deref(),
                Some("Bourne Again Shell (bash)")
            );
        }

        #[test]
        fn aliases_point_at_known_syntaxes_and_never_shadow_one() {
            let set = syntaxes();
            for (alias, target) in NAME_ALIASES.iter().chain(EXTENSION_ALIASES) {
                assert!(
                    set.find_syntax_by_extension(target).is_some(),
                    "{alias} borrows unknown {target}"
                );
                assert!(
                    set.find_syntax_by_extension(alias).is_none(),
                    "{alias} is known already"
                );
            }
            for (alias, _) in EXTENSION_ALIASES {
                assert_eq!(*alias, alias.to_ascii_lowercase(), "{alias}");
            }
        }

        fn scopes(names: &[&str]) -> Vec<Scope> {
            names.iter().map(|name| Scope::new(name).unwrap()).collect()
        }

        #[test]
        fn scopes_map_to_categories() {
            let of = |names: &[&str]| categorize(&scopes(names));
            assert_eq!(of(&["source.rust"]), None);
            assert_eq!(
                of(&[
                    "source.rust",
                    "comment.line.double-slash.rust",
                    "punctuation.definition.comment.rust"
                ]),
                Some(Category::Comment)
            );
            assert_eq!(
                of(&["source.rust", "string.quoted.double.rust"]),
                Some(Category::String)
            );
            assert_eq!(
                of(&[
                    "source.rust",
                    "string.quoted.double.rust",
                    "punctuation.definition.string.begin.rust"
                ]),
                Some(Category::String)
            );
            assert_eq!(
                of(&[
                    "source.rust",
                    "string.quoted.double.rust",
                    "constant.character.escape.rust"
                ]),
                Some(Category::Constant)
            );
            assert_eq!(
                of(&["source.rust", "constant.numeric.integer.decimal.rust"]),
                Some(Category::Constant)
            );
            assert_eq!(
                of(&["source.rust", "keyword.control.rust"]),
                Some(Category::Keyword)
            );
            assert_eq!(
                of(&["source.rust", "storage.type.function.rust"]),
                Some(Category::Keyword)
            );
            assert_eq!(
                of(&["source.rust", "keyword.operator.assignment.rust"]),
                None
            );
            assert_eq!(
                of(&[
                    "source.rust",
                    "meta.function.rust",
                    "entity.name.function.rust"
                ]),
                Some(Category::Function)
            );
            assert_eq!(
                of(&["source.rust", "entity.name.struct.rust"]),
                Some(Category::Type)
            );
            assert_eq!(
                of(&["source.python", "support.type.python"]),
                Some(Category::Type)
            );
        }

        fn rust() -> &'static SyntaxReference {
            detect(syntaxes(), "a.rs", "").unwrap()
        }

        /// All of `lines` from the start, in one go.
        fn from_start(lines: &[String]) -> Vec<LineSpans> {
            let mut at = start(rust());
            lines
                .iter()
                .map(|line| step(syntaxes(), &mut at, line, true))
                .collect()
        }

        /// A Rust text of `count` lines, a block comment across the
        /// chunks' boundaries now and then.
        fn rust_text(count: usize) -> Vec<String> {
            (0..count)
                .map(|idx| match idx % 300 {
                    250 => "/* a comment".to_string(),
                    299 => "end */ let x = 1;".to_string(),
                    251..=298 => format!("still comment {idx}"),
                    _ => format!("fn f{idx}() -> u32 {{ \"s\".len() as u32 + {idx} }}"),
                })
                .collect()
        }

        #[test]
        fn a_line_is_coloured_in_character_columns() {
            let line = "let zażółć = \"x\"; // ok".to_string();
            let spans = &from_start(&[line])[0];
            assert!(spans.contains(&(0, 3, Category::Keyword)), "{spans:?}");
            // The string starts at character 13, not at byte 17.
            assert!(
                spans
                    .iter()
                    .any(|&(start, _, cat)| start == 13 && cat == Category::String),
                "{spans:?}"
            );
            assert!(spans.contains(&(18, 23, Category::Comment)), "{spans:?}");
        }

        #[test]
        fn resuming_from_a_checkpoint_gives_the_same_colours() {
            let lines = rust_text(CHUNK * 3);
            let whole = from_start(&lines);
            assert!(
                whole[260]
                    .iter()
                    .all(|&(_, _, cat)| cat == Category::Comment)
            );
            let mut at = start(rust());
            let mut checkpoints = vec![at.clone()];
            for chunk in lines.chunks(CHUNK) {
                for line in chunk {
                    step(syntaxes(), &mut at, line, false);
                }
                checkpoints.push(at.clone());
            }
            for (idx, checkpoint) in checkpoints.iter().take(3).enumerate() {
                let mut at = checkpoint.clone();
                let again: Vec<LineSpans> = lines[idx * CHUNK..(idx + 1) * CHUNK]
                    .iter()
                    .map(|line| step(syntaxes(), &mut at, line, true))
                    .collect();
                assert_eq!(again, whole[idx * CHUNK..(idx + 1) * CHUNK], "chunk {idx}");
            }
        }

        #[test]
        fn a_long_line_is_left_plain_and_the_next_still_coloured() {
            let lines = vec![
                "let a = 1;".to_string(),
                format!("let b = \"{}\";", "x".repeat(LONG_LINE)),
                "let c = 2;".to_string(),
            ];
            let spans = from_start(&lines);
            assert!(spans[1].is_empty());
            assert_eq!(spans[2], spans[0]);
        }

        /// The worker's colours of what's on screen, once they've come.
        fn settled(lines: &Arc<Vec<String>>, name: &str, first: usize, last: usize) -> Visible {
            for _ in 0..500 {
                let shown = visible(lines, name, first, last);
                if !is_pending() {
                    return shown;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("no colours came");
        }

        #[test]
        fn the_worker_colours_the_middle_as_from_the_start() {
            let lines = Arc::new(rust_text(CHUNK * 8));
            let whole = from_start(&lines);
            let (first, last) = (CHUNK * 5 + 10, CHUNK * 5 + 40);
            let shown = settled(&lines, "a.rs", first, last);
            for (line, spans) in whole.iter().enumerate().take(last + 1).skip(first) {
                let expected = spans
                    .iter()
                    .flat_map(|&(start, end, cat)| (start..end).map(move |col| (col, cat)));
                for (col, cat) in expected {
                    assert_eq!(
                        shown.category(line, col as usize),
                        Some(cat),
                        "{line}:{col}"
                    );
                }
            }
            // Scrolled back up: worked out again from a checkpoint.
            let shown = settled(&lines, "a.rs", 0, 20);
            assert_eq!(shown.category(0, 0), Some(Category::Keyword));
            forget();
            assert!(!is_pending());
        }

        #[test]
        fn plain_text_is_never_pending() {
            let lines = Arc::new(vec!["just words".to_string()]);
            let shown = settled(&lines, "notes.txt", 0, 0);
            assert!(!shown.any());
            forget();
        }

        #[test]
        fn another_text_stops_the_worker_of_the_one_before() {
            let lines = Arc::new(rust_text(CHUNK * 40));
            visible(&lines, "a.rs", CHUNK * 39, CHUNK * 39 + 10);
            let old = JOB.with(|cell| Arc::clone(&cell.borrow().as_ref().unwrap().shared));
            let other = Arc::new(vec!["fn main() {}".to_string()]);
            let shown = settled(&other, "b.rs", 0, 0);
            assert_eq!(shown.category(0, 0), Some(Category::Keyword));
            assert!(old.cancel.load(Ordering::Relaxed));
            for _ in 0..500 {
                if old.lock().finished {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(old.lock().finished, "the old worker ended");
            forget();
        }

        /// The editor's colours of what's on screen, once they've come.
        fn settled_edit(
            colours: &mut Highlight,
            lines: &[String],
            first: usize,
            last: usize,
        ) -> Visible {
            for _ in 0..500 {
                colours.visible(lines, "a.rs", first, last);
                if !colours.is_pending() {
                    return colours.visible(lines, "a.rs", first, last);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("no colours came");
        }

        /// Every character of `lines` on screen in `shown` is coloured as
        /// it is when the whole text is worked out from the start.
        fn assert_as_from_start(shown: &Visible, lines: &[String]) {
            for (line, (text, spans)) in lines.iter().zip(from_start(lines)).enumerate() {
                for col in 0..text.chars().count() {
                    let expected = spans
                        .iter()
                        .find(|&&(start, end, _)| start as usize <= col && col < end as usize)
                        .map(|&(_, _, category)| category);
                    assert_eq!(shown.category(line, col), expected, "{line}:{col} {text}");
                }
            }
        }

        /// The editor's text replaced at line `line` (no line break added
        /// or taken), and the colours told.
        fn edit_line(colours: &mut Highlight, lines: &mut [String], line: usize, text: &str) {
            lines[line] = text.to_string();
            colours.edited(line, line, line, lines.len());
        }

        fn chunk_of(shown: &Visible, chunk: usize) -> Chunk {
            Arc::clone(shown.chunks[chunk - shown.first_chunk].as_ref().unwrap())
        }

        #[test]
        fn an_edit_in_the_middle_recolours_from_there_and_keeps_what_is_before() {
            let mut lines = rust_text(CHUNK * 4);
            let last = lines.len() - 1;
            let mut colours = Highlight::default();
            let before = settled_edit(&mut colours, &lines, 0, last);
            assert_as_from_start(&before, &lines);
            let line = CHUNK * 2 + 5;
            edit_line(&mut colours, &mut lines, line, "let x = \"edited\";");
            // Typing costs the worker that chunk, not the whole text.
            assert_eq!(colours.job.as_ref().unwrap().shared.lock().to_parse(), [2]);
            let after = settled_edit(&mut colours, &lines, 0, last);
            assert_eq!(after.category(line, 0), Some(Category::Keyword));
            assert_eq!(after.category(line, 9), Some(Category::String));
            assert_as_from_start(&after, &lines);
            // The chunks before it kept their colours as they were; and the
            // one after too, as the edited chunk ended as it did before.
            for chunk in [0, 1, 3] {
                assert!(
                    Arc::ptr_eq(&chunk_of(&before, chunk), &chunk_of(&after, chunk)),
                    "chunk {chunk}"
                );
            }
            assert!(!Arc::ptr_eq(&chunk_of(&before, 2), &chunk_of(&after, 2)));
        }

        #[test]
        fn opening_a_block_comment_recolours_the_lines_after_it() {
            let mut lines: Vec<String> = (0..CHUNK * 4)
                .map(|idx| format!("let v{idx} = 1;"))
                .collect();
            let last = lines.len() - 1;
            let mut colours = Highlight::default();
            let before = settled_edit(&mut colours, &lines, 0, last);
            assert_eq!(before.category(CHUNK * 3, 0), Some(Category::Keyword));
            edit_line(&mut colours, &mut lines, CHUNK + 10, "/* open");
            let after = settled_edit(&mut colours, &lines, 0, last);
            assert_eq!(after.category(CHUNK + 9, 0), Some(Category::Keyword));
            assert_eq!(after.category(CHUNK * 3, 0), Some(Category::Comment));
            assert_as_from_start(&after, &lines);
            assert!(Arc::ptr_eq(&chunk_of(&before, 0), &chunk_of(&after, 0)));
            // And closed again: back as it was.
            edit_line(&mut colours, &mut lines, CHUNK + 10, "let open = 1;");
            let closed = settled_edit(&mut colours, &lines, 0, last);
            assert_eq!(closed.category(CHUNK * 3, 0), Some(Category::Keyword));
            assert_as_from_start(&closed, &lines);
        }

        #[test]
        fn lines_added_and_removed_recolour_from_there() {
            let mut lines = rust_text(CHUNK * 3);
            let last = lines.len() - 1;
            let mut colours = Highlight::default();
            let before = settled_edit(&mut colours, &lines, 0, last + 2);
            // Enter in the middle of a line in the second chunk.
            let at = CHUNK + 3;
            let tail = lines[at].split_off(10);
            lines.insert(at + 1, tail);
            colours.edited(at, at, at + 1, lines.len());
            let after = settled_edit(&mut colours, &lines, 0, last + 1);
            assert_as_from_start(&after, &lines);
            assert!(Arc::ptr_eq(&chunk_of(&before, 0), &chunk_of(&after, 0)));
            // Two lines (one of them the comment's start) joined into one.
            let joined = lines.remove(251);
            lines[250].push_str(&joined);
            colours.edited(250, 251, 250, lines.len());
            let after = settled_edit(&mut colours, &lines, 0, last);
            assert_as_from_start(&after, &lines);
        }

        #[test]
        fn till_new_colours_come_the_old_ones_show_moved_with_their_lines() {
            let line = |category| Arc::new(vec![vec![(0, 3, category)]; CHUNK]);
            let mut state = State {
                lines: CHUNK,
                shown: (0, 20),
                ..State::default()
            };
            let mut spans = (*line(Category::Keyword)).clone();
            spans[5] = vec![(0, 3, Category::Comment)];
            spans[6] = vec![(0, 3, Category::String)];
            state.done.insert(0, Arc::new(spans));
            // Enter on line 5: what was line 6 is now line 7.
            keep_stale(&mut state, 5, 5, 6);
            let stale = state.stale.clone().unwrap();
            assert_eq!(stale[&4][0].2, Category::Keyword);
            assert_eq!(stale[&5][0].2, Category::Comment, "the edited line");
            assert!(!stale.contains_key(&6), "the new line");
            assert_eq!(stale[&7][0].2, Category::String);
            // Shown while its chunk's new colours haven't come.
            state.done.clear();
            let shown = state.visible(0, 0);
            assert_eq!(shown.category(7, 1), Some(Category::String));
            assert_eq!(shown.category(6, 1), None);
        }

        #[test]
        fn work_on_a_chunk_an_edit_reached_is_thrown_away() {
            let lines = rust_text(CHUNK * 3);
            let mut colours = Highlight::default();
            settled_edit(&mut colours, &lines, 0, lines.len() - 1);
            let shared = Arc::clone(&colours.job.as_ref().unwrap().shared);
            // As if the worker were at chunk 0, then 2, when chunk 1 is
            // edited.
            shared.lock().parsing = Some((0, false));
            colours.edited(CHUNK + 1, CHUNK + 1, CHUNK + 2, lines.len() + 1);
            assert_eq!(shared.lock().parsing, Some((0, false)));
            shared.lock().parsing = Some((2, false));
            colours.edited(CHUNK + 1, CHUNK + 1, CHUNK + 1, lines.len() + 1);
            assert_eq!(shared.lock().parsing, Some((2, true)));
            shared.lock().parsing = None;
        }

        #[test]
        fn another_name_starts_the_editor_colours_afresh() {
            let lines = vec!["fn main() {}".to_string()];
            let mut colours = Highlight::default();
            let shown = settled_edit(&mut colours, &lines, 0, 0);
            assert_eq!(shown.category(0, 0), Some(Category::Keyword));
            // Saved as plain text.
            colours.visible(&lines, "a.txt", 0, 0);
            for _ in 0..500 {
                if !colours.is_pending() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(!colours.visible(&lines, "a.txt", 0, 0).any());
            colours.forget();
            assert!(!colours.is_pending());
        }

        #[test]
        fn a_shebang_typed_in_tells_the_language_once_saved() {
            fn settled(colours: &mut Highlight, lines: &[String]) -> Visible {
                for _ in 0..500 {
                    colours.visible(lines, "run", 0, 1);
                    if !colours.is_pending() {
                        return colours.visible(lines, "run", 0, 1);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                panic!("no colours came");
            }
            let mut lines = vec!["".to_string(), "echo 'hi'".to_string()];
            let mut colours = Highlight::default();
            assert!(!settled(&mut colours, &lines).any());
            edit_line(&mut colours, &mut lines, 0, "#!/bin/bash");
            // Not before it's saved: the language is told when the job starts.
            assert!(!settled(&mut colours, &lines).any());
            colours.saved(&lines);
            assert_eq!(
                settled(&mut colours, &lines).category(1, 5),
                Some(Category::String)
            );
            // A save that leaves the first line be keeps the colours as they are.
            let kept = chunk_of(&settled(&mut colours, &lines), 0);
            colours.saved(&lines);
            assert!(Arc::ptr_eq(
                &kept,
                &chunk_of(&colours.visible(&lines, "run", 0, 1), 0)
            ));
        }
    }
}
