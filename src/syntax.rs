//! Syntax colours for the quick view's text (F3), worked out off the UI
//! thread: the preview shows the text plain at once, and colours each part
//! as it's ready (the main loop redraws often while `is_pending`).
//!
//! What a line is (comment, string, keyword…) is all that's kept, not a
//! colour: `ui` picks the colour for the palette in use, so switching it
//! needs nothing worked out again, and no syntect theme is needed at all.
//!
//! Without the `syntax` feature this is only the facade: nothing is ever
//! coloured, and nothing is pending.

use std::sync::Arc;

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
/// characters, as the preview's columns are), in order, plain text left out.
pub type LineSpans = Vec<(u32, u32, Category)>;

/// The colours of a run of `CHUNK` lines (fewer at the end).
pub type Chunk = Arc<Vec<LineSpans>>;

/// Lines are worked out, kept and resumed in runs this long.
pub const CHUNK: usize = 256;

/// Lines longer than this (in bytes) are left plain: a minified file's one
/// line could keep the worker busy for seconds.
#[cfg(feature = "syntax")]
pub const LONG_LINE: usize = 16 * 1024;

/// What there is of the colours of the lines on screen.
#[derive(Default)]
pub struct Visible {
    first_chunk: usize,
    chunks: Vec<Option<Chunk>>,
}

impl Visible {
    /// What the character at `col` of line `line` is, if it's known yet
    /// and anything but plain.
    pub fn category(&self, line: usize, col: usize) -> Option<Category> {
        let chunk = self
            .chunks
            .get((line / CHUNK).checked_sub(self.first_chunk)?)?
            .as_ref()?;
        let spans = chunk.get(line % CHUNK)?;
        let col = col as u32;
        let idx = spans.partition_point(|&(_, end, _)| end <= col);
        spans
            .get(idx)
            .filter(|&&(start, _, _)| start <= col)
            .map(|&(_, _, category)| category)
    }

    /// Whether any line on screen has its colours yet.
    #[cfg(all(test, feature = "syntax"))]
    pub fn any(&self) -> bool {
        self.chunks.iter().any(Option::is_some)
    }
}

/// Whether the syntax highlighting can be had at all (the `syntax`
/// feature built in).
pub const AVAILABLE: bool = cfg!(feature = "syntax");

#[cfg(feature = "syntax")]
pub use engine::{forget, is_pending, visible};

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

#[cfg(feature = "syntax")]
mod engine {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

    use super::{CHUNK, Category, Chunk, LONG_LINE, LineSpans, Visible};

    /// How many lines past the bottom of the screen are worked out ahead,
    /// so scrolling on finds them coloured already.
    const AHEAD: usize = CHUNK;

    /// How many chunks' colours are kept: those farthest from the screen go
    /// first, and are worked out again from their checkpoint if needed.
    const KEPT_CHUNKS: usize = 64;

    /// The bundled syntaxes, loaded once, by the first worker that needs
    /// them (never on the UI thread).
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
    }

    #[derive(Default)]
    struct State {
        /// The chunks wanted now: those on screen and just after.
        wanted: (usize, usize),
        done: HashMap<usize, Chunk>,
        /// No colours are coming: no syntax for it, or the worker has
        /// ended.
        finished: bool,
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
    struct Job {
        /// Held, so another text can't come at the same address: which
        /// text is the job's is told by the pointer. The preview's caches
        /// make a new one exactly when a file changes (its path,
        /// modification time or size: see `preview::read_file`).
        lines: Arc<Vec<String>>,
        name: String,
        shared: Arc<Shared>,
    }

    impl Job {
        fn spawn(lines: &Arc<Vec<String>>, name: &str) -> Job {
            let shared = Arc::new(Shared {
                state: Mutex::new(State::default()),
                wake: Condvar::new(),
                cancel: AtomicBool::new(false),
            });
            let (text, from, worker) = (Arc::clone(lines), name.to_string(), Arc::clone(&shared));
            let spawned = std::thread::Builder::new()
                .name("syntax".into())
                .spawn(move || work(&worker, &text, &from));
            if spawned.is_err() {
                shared.lock().finished = true;
            }
            Job {
                lines: Arc::clone(lines),
                name: name.to_string(),
                shared,
            }
        }

        fn is_of(&self, lines: &Arc<Vec<String>>, name: &str) -> bool {
            Arc::ptr_eq(&self.lines, lines) && self.name == name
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

    /// The worker: waits for chunks to be wanted, and works each out from
    /// the nearest checkpoint before it. Checkpoints (where parsing stood
    /// at each chunk's start) are kept for every chunk reached; colours
    /// only for the chunks near the screen.
    fn work(shared: &Arc<Shared>, lines: &[String], name: &str) {
        let _finish = FinishOnDrop(Arc::clone(shared));
        let set = syntaxes();
        let first = lines.first().map_or("", String::as_str);
        let Some(syntax) = detect(set, name, first) else {
            return;
        };
        let chunks = lines.len().div_ceil(CHUNK);
        let mut checkpoints: Vec<Checkpoint> = vec![start(syntax)];
        loop {
            let (target, wanted) = {
                let mut state = shared.lock();
                loop {
                    if shared.cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let (lo, hi) = state.wanted;
                    let missing = (lo..=hi.min(chunks.saturating_sub(1)))
                        .find(|chunk| *chunk < chunks && !state.done.contains_key(chunk));
                    if let Some(chunk) = missing {
                        break (chunk, state.wanted);
                    }
                    state = shared
                        .wake
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };
            let mut chunk = target.min(checkpoints.len() - 1);
            let mut at = checkpoints[chunk].clone();
            while chunk <= target {
                let record = (wanted.0..=wanted.1).contains(&chunk);
                let end = ((chunk + 1) * CHUNK).min(lines.len());
                let mut spans = Vec::with_capacity(if record { end - chunk * CHUNK } else { 0 });
                for line in &lines[chunk * CHUNK..end] {
                    if shared.cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let line_spans = step(set, &mut at, line, record);
                    if record {
                        spans.push(line_spans);
                    }
                }
                if checkpoints.len() == chunk + 1 {
                    checkpoints.push(at.clone());
                }
                if record {
                    let mut state = shared.lock();
                    state.done.insert(chunk, Arc::new(spans));
                    evict(&mut state);
                }
                chunk += 1;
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
                *slot = Some(Job::spawn(lines, name));
            }
            let Some(job) = slot.as_ref() else {
                return Visible::default();
            };
            let (lo, hi) = (first / CHUNK, (last + AHEAD) / CHUNK);
            let mut state = job.shared.lock();
            if state.wanted != (lo, hi) {
                state.wanted = (lo, hi);
                job.shared.wake.notify_all();
            }
            Visible {
                first_chunk: lo,
                chunks: (lo..=last / CHUNK)
                    .map(|chunk| state.done.get(&chunk).cloned())
                    .collect(),
            }
        })
    }

    /// Whether colours for what's on screen are still coming: the main
    /// loop then redraws more often, to show them once they're there.
    pub fn is_pending() -> bool {
        JOB.with(|cell| {
            cell.borrow().as_ref().is_some_and(|job| {
                let state = job.shared.lock();
                let chunks = job.lines.len().div_ceil(CHUNK);
                let (lo, hi) = state.wanted;
                !state.finished
                    && (lo..=hi.min(chunks.saturating_sub(1)))
                        .any(|chunk| chunk < chunks && !state.done.contains_key(&chunk))
            })
        })
    }

    /// Stops working out colours: the preview shows something else now.
    pub fn forget() {
        JOB.with(|cell| *cell.borrow_mut() = None);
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
    }
}
