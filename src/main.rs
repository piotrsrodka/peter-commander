mod app;
mod archive;
mod bulk_rename;
mod clipboard;
mod editor;
#[cfg(test)]
mod editor_spec_tests;
mod fs_ops;
mod git;
mod git_diff;
mod git_remote;
mod hex;
mod image_preview;
mod job;
mod linux_console;
mod logging;
mod menu;
mod pack;
mod pane;
mod preview;
mod state;
mod syntax;
mod transfer;
#[cfg(target_os = "linux")]
mod tty_image;
mod ui;

use std::env;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
#[cfg(target_os = "linux")]
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::ExecutableCommand;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Position;
use signal_hook::consts::TERM_SIGNALS;
use signal_hook::flag;

use app::{App, Dialog, DialogHit, ExternalRequest, StartDirs};
use editor::Editor;
use menu::{Action, FN_KEYS};

fn restore_terminal() {
    reset_pointer();
    let _ = io::stdout().execute(DisableBracketedPaste);
    let _ = disable_raw_mode();
    let _ = io::stdout().execute(DisableMouseCapture);
    let _ = io::stdout().execute(LeaveAlternateScreen);
    // Hidden while drawing; on a panic nothing else would show it again.
    let _ = io::stdout().execute(crossterm::cursor::Show);
}

/// The mouse pointer's shape over what's under it (see `pointer_shape`),
/// as the terminal is asked for it by OSC 22 with the CSS cursor names;
/// a terminal that doesn't know it ignores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pointer {
    /// The arrow: nothing to click, or a file row.
    Default,
    /// The hand: a button, a menu, a header, a path that copies.
    Hand,
    /// The divider between the panes, to drag.
    ColResize,
    /// Text a click places the cursor in: the editor's, the command line's.
    Text,
}

impl Pointer {
    fn name(self) -> &'static str {
        match self {
            Pointer::Default => "default",
            Pointer::Hand => "pointer",
            Pointer::ColResize => "ew-resize",
            Pointer::Text => "text",
        }
    }
}

/// The shape last asked of the terminal, as `Pointer as u8 + 1`; 0 while
/// it's the terminal's own (never asked, or given back). Global, so that
/// `restore_terminal` — the panic hook's too — gives it back only if it
/// was ever taken.
static POINTER_SHOWN: AtomicU8 = AtomicU8::new(0);

/// Asks the terminal for `shape`, unless that's what it shows already.
/// Best-effort, as the terminal may not even know the sequence.
fn show_pointer(shape: Pointer) {
    let code = shape as u8 + 1;
    if POINTER_SHOWN.swap(code, Ordering::Relaxed) != code {
        write_pointer(shape.name());
    }
}

/// Gives the pointer back to the terminal (an empty name: its own shape,
/// which isn't always the arrow — over a shell, the text one), if it was
/// ever asked for another.
fn reset_pointer() {
    if POINTER_SHOWN.swap(0, Ordering::Relaxed) != 0 {
        write_pointer("");
    }
}

fn write_pointer(name: &str) {
    use io::Write as _;
    let mut stdout = io::stdout();
    let _ = write!(stdout, "\x1b]22;{name}\x1b\\");
    let _ = stdout.flush();
}

/// What the command line asks for, before any terminal setup.
#[derive(Debug, PartialEq, Eq)]
enum CliRequest {
    /// Start the UI, optionally in the given left/right pane directories
    /// (as typed; checked by `resolve_dir` once parsing is done).
    Run {
        left: Option<OsString>,
        right: Option<OsString>,
    },
    /// `--edit` (or run as `pce`): the built-in editor alone, on `file` (or
    /// an untitled text), at `line` (`+N`, counted from 1).
    Edit {
        line: Option<usize>,
        file: Option<OsString>,
    },
    Version,
    Help,
    /// A usage mistake, reported with the usage text and exit code 2.
    Invalid(String),
}

/// The command line as given — the program's name first, since run as
/// `pce` (a link to this binary, or the launcher) it's the editor alone,
/// as with `--edit`. Taken as the system gives it, not as UTF-8: a name
/// in another encoding is still a name.
fn parse_cli<I: IntoIterator<Item = OsString>>(argv: I) -> CliRequest {
    let mut argv = argv.into_iter();
    let program = argv.next().unwrap_or_default();
    let as_pce = Path::new(&program)
        .file_stem()
        .is_some_and(|stem| stem == "pce");
    if as_pce {
        parse_args(std::iter::once(OsString::from("--edit")).chain(argv))
    } else {
        parse_args(argv)
    }
}

/// `-V`/`-v`/`--version`/`-version` and `-h`/`--help` win wherever they
/// appear; otherwise up to two directories, for the left and right pane.
/// A bare `version` is a directory name like any other, so `pc version`
/// opens it. After `--` nothing is an option any more — sudoedit and
/// visudo call `$EDITOR -- FILE` (or `+N -- FILE`), and a name may start
/// with `-`.
fn parse_args<I: IntoIterator<Item = OsString>>(args: I) -> CliRequest {
    // Each name, and whether it came after `--`.
    let mut names: Vec<(OsString, bool)> = Vec::new();
    let mut invalid = None;
    let mut edit = false;
    let mut options_done = false;
    for arg in args {
        if options_done {
            names.push((arg, true));
            continue;
        }
        match arg.to_str() {
            Some("--") => options_done = true,
            Some("-V" | "-v" | "--version" | "-version") => return CliRequest::Version,
            Some("-h" | "--help") => return CliRequest::Help,
            Some("--edit") => edit = true,
            Some(option) if option.len() > 1 && option.starts_with('-') => {
                invalid.get_or_insert(format!("unknown option '{option}'"));
            }
            _ => names.push((arg, false)),
        }
    }
    if let Some(message) = invalid {
        return CliRequest::Invalid(message);
    }
    if edit {
        return parse_edit_args(names);
    }
    if names.len() > 2 {
        return CliRequest::Invalid(format!(
            "too many directories: expected at most 2 (left and right pane), got {}",
            names.len()
        ));
    }
    let mut dirs = names.into_iter().map(|(name, _)| name);
    CliRequest::Run {
        left: dirs.next(),
        right: dirs.next(),
    }
}

/// `--edit [+N] [FILE]`: a line to start on, as vim and nano take it, and
/// one file at most. A `+` not followed by digits is a file name, and so
/// is anything after `--`.
fn parse_edit_args(names: Vec<(OsString, bool)>) -> CliRequest {
    let mut names = names.into_iter().peekable();
    let line = names
        .next_if(|(name, after_dashes)| {
            !after_dashes
                && name.to_str().is_some_and(|name| {
                    name.len() > 1
                        && name.starts_with('+')
                        && name[1..].bytes().all(|b| b.is_ascii_digit())
                })
        })
        .and_then(|(name, _)| name.to_str()?[1..].parse().ok());
    let file = names.next().map(|(name, _)| name);
    if let Some((extra, _)) = names.next() {
        return CliRequest::Invalid(format!(
            "--edit takes one file, not also '{}'",
            extra.to_string_lossy()
        ));
    }
    CliRequest::Edit { line, file }
}

/// What `pce` (or `--edit`) starts: on a directory — `$EDITOR .`, as
/// tmux layouts and the like run it, expecting nvim's file browser — the
/// file manager, its left pane there, just as `peter-commander DIR` (`+N`
/// then means nothing); on anything else, the editor alone.
fn start_for_edit(file: Option<&Path>, line: Option<usize>) -> std::result::Result<Start, String> {
    if let Some(arg) = file
        && arg.is_dir()
    {
        return Ok(Start::Panes(StartDirs {
            left: Some(resolve_dir(arg)?),
            right: None,
        }));
    }
    Ok(Start::Editor(Box::new(editor_for(file, line)?)))
}

/// The editor `pce` starts with, or why it can't — said before the
/// terminal switches to the UI, so it lands in the shell (or in git's
/// output, as `core.editor`). A name that isn't there yet is a new file,
/// made on the first save.
fn editor_for(file: Option<&Path>, line: Option<usize>) -> std::result::Result<Editor, String> {
    let mut editor = match file {
        None => Editor::untitled(),
        Some(given) => {
            let arg = given.display();
            let path =
                std::path::absolute(given).map_err(|err| format!("cannot edit '{arg}': {err}"))?;
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => {
                    return Err(format!("cannot edit '{arg}': it's a directory"));
                }
                Ok(_) => {
                    Editor::read(&path).map_err(|why| format!("cannot edit '{arg}': {why}"))?
                }
                // New, in a directory that's there: made on the first save.
                // A link whose target isn't there yet is the same, the
                // target being the new file (the link stays a link).
                Err(err)
                    if err.kind() == io::ErrorKind::NotFound
                        && !given
                            .to_string_lossy()
                            .ends_with(['/', std::path::MAIN_SEPARATOR]) =>
                {
                    let target = fs_ops::link_target(&path);
                    if !target.parent().is_some_and(Path::is_dir) {
                        return Err(format!("cannot edit '{arg}': {err}"));
                    }
                    Editor::new_file(target)
                }
                Err(err) => return Err(format!("cannot edit '{arg}': {err}")),
            }
        }
    };
    if let Some(line) = line {
        editor.go_to_line(line);
    }
    Ok(editor)
}

/// Turns a directory argument into an absolute path, or says why it can't
/// be opened — checked before the terminal switches to the UI, so the
/// message lands in the shell the user typed the command in.
fn resolve_dir(arg: &Path) -> std::result::Result<PathBuf, String> {
    let path = arg;
    let arg = arg.display();
    let resolved = path
        .canonicalize()
        .map_err(|err| format!("cannot open '{arg}': {err}"))?;
    if !resolved.is_dir() {
        return Err(format!("'{arg}' is not a directory"));
    }
    Ok(resolved)
}

fn version_text() -> String {
    format!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
}

fn usage_text() -> String {
    let name = env!("CARGO_PKG_NAME");
    format!(
        "{}\n{}\n\n\
         Usage:\n  \
         {name}                      Start with the panes as usual (below)\n  \
         {name} LEFT_DIR             Open the left pane in LEFT_DIR\n  \
         {name} LEFT_DIR RIGHT_DIR   Open the left and right pane\n  \
         {name} --edit [+N] [FILE]   Just the editor, on FILE (at line N);\n  \
         pce [+N] [FILE]                      the same, also as $EDITOR\n  \
         pce DIR                              The panes, the left one in DIR\n  \
         {name} -h, --help           Print this help\n  \
         {name} -V, -v, --version    Print the version (-version works too)\n\n\
         As usual, the left pane starts in the current directory, or\n\
         where you left it with \"Restore last session\" (Options > Settings);\n\
         the right pane starts where you left it. First run: both in the\n\
         current directory.\n\n\
         The editor alone (pce) closes with Esc, F10 or Ctrl+Q, asking first\n\
         about unsaved changes. A FILE that isn't there yet is made on the\n\
         first save; without one, Save asks for a name. For git:\n  \
         git config --global core.editor pce\n",
        version_text(),
        env!("CARGO_PKG_DESCRIPTION"),
    )
}

fn main() -> Result<()> {
    let start = match parse_cli(env::args_os()) {
        CliRequest::Edit { line, file } => {
            match start_for_edit(file.as_deref().map(Path::new), line) {
                Ok(start) => start,
                Err(message) => {
                    eprintln!("pce: {message}");
                    std::process::exit(1);
                }
            }
        }
        CliRequest::Run { left, right } => {
            let resolve = |arg: Option<OsString>| {
                arg.as_deref()
                    .map(|arg| resolve_dir(Path::new(arg)))
                    .transpose()
            };
            match resolve(left).and_then(|left| {
                Ok(StartDirs {
                    left,
                    right: resolve(right)?,
                })
            }) {
                Ok(dirs) => Start::Panes(dirs),
                Err(message) => {
                    eprintln!("error: {message}");
                    std::process::exit(2);
                }
            }
        }
        CliRequest::Version => {
            println!("{}", version_text());
            return Ok(());
        }
        CliRequest::Help => {
            print!("{}", usage_text());
            return Ok(());
        }
        CliRequest::Invalid(message) => {
            eprint!("error: {message}\n\n{}", usage_text());
            std::process::exit(2);
        }
    };

    let default_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        logging::log_error(&format!("panic: {info}"));
        default_panic_hook(info);
    }));

    let should_exit = Arc::new(AtomicBool::new(false));
    // TERM_SIGNALS is itself platform-appropriate: no SIGHUP/SIGQUIT on
    // Windows, since those don't exist there.
    for &signal in TERM_SIGNALS {
        flag::register(signal, Arc::clone(&should_exit))?;
    }

    // Before the terminal is the UI's, so what goes wrong (a directory
    // that can't be listed) is said plainly in the shell.
    let app = match start {
        Start::Panes(start_dirs) => App::with_start_dirs(start_dirs),
        Start::Editor(editor) => App::editor_only(*editor),
    };
    let app = match app {
        Ok(app) => app,
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::exit(1);
        }
    };
    let mouse_capture_enabled = app.mouse_capture;

    enable_raw_mode().context("enable_raw_mode")?;
    let mut stdout = io::stdout();
    stdout
        .execute(EnterAlternateScreen)
        .context("EnterAlternateScreen")?;
    if mouse_capture_enabled {
        stdout
            .execute(EnableMouseCapture)
            .context("EnableMouseCapture")?;
    }
    enable_bracketed_paste();
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("Terminal::new")?;

    let result = run(&mut terminal, &should_exit, mouse_capture_enabled, app);

    restore_terminal();

    match result {
        Err(err) => {
            logging::log_error(&format!("fatal: {err:?}"));
            Err(err)
        }
        // `pce` ending after an in-place save failed part-way: whoever is
        // waiting for the editor (git, crontab, sudoedit) is told it
        // failed, so it doesn't take a damaged file.
        Ok(Some(damaged)) => {
            eprintln!(
                "pce: saving {} failed part-way; the file may be damaged",
                damaged.display()
            );
            std::process::exit(1);
        }
        Ok(None) => Ok(()),
    }
}

/// What `main` starts: the file manager, or (`pce`) the editor alone.
enum Start {
    Panes(StartDirs),
    Editor(Box<Editor>),
}

fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    should_exit: &AtomicBool,
    mouse_capture_enabled: bool,
    mut app: App,
) -> Result<Option<PathBuf>> {
    // Tracks what's actually been sent to the terminal, so a change to the
    // live "Capture mouse" setting (toggled in the Settings dialog) can be
    // applied the moment it happens, not just at the next TUI suspend.
    let mut mouse_capture_applied = mouse_capture_enabled;
    let console = linux_console::Console::detect();
    // Where the mouse was last reported, to shape the pointer by what's
    // under it after each frame — a dialog may open under a still mouse.
    let mut mouse_at: Option<Position> = None;
    // The Linux console would print OSC 22 rather than ignore it, and the
    // Windows console has no use for it.
    let shapes_pointer = cfg!(unix) && console.is_none();

    while !app.should_quit && !should_exit.load(Ordering::Relaxed) {
        if app.mouse_capture != mouse_capture_applied {
            set_mouse_capture(app.mouse_capture)?;
            mouse_capture_applied = app.mouse_capture;
        }

        if app.image_preview_needs_detection() {
            app.image_preview.detect();
            // In case the terminal printed any of a query it doesn't know;
            // a terminal this quiet isn't worth quitting over.
            let _ = terminal.clear();
        }
        // A zoomed font (Ctrl+/Ctrl- in the terminal) means cells of another
        // size in pixels: pictures are re-encoded for it, and whatever was
        // drawn for the old size is wiped, even if the column and row
        // counts stayed the same and the terminal didn't resize.
        if app.image_preview.refresh_cell_size() {
            let _ = terminal.clear();
        }

        // A flash message whose time is up goes from this frame.
        app.expire_flash(Instant::now());

        // One finished frame at a time: a terminal that knows synchronized
        // updates shows nothing of a redraw until it's done, so resizing
        // (which clears the whole screen first) doesn't flicker. Others
        // ignore it; the Linux console is left out to be safe.
        let sync = console.is_none();
        if sync {
            terminal.backend_mut().execute(BeginSynchronizedUpdate)?;
        }
        // Kitty: the picture sent before goes before a new one is drawn.
        // Best-effort, like the frame: not worth leaving the update open.
        if let Some(delete) = app.image_preview.before_frame(app.quick_view) {
            let _ = write_raw(terminal, &delete);
        }
        let drawn = terminal
            .draw(|frame| {
                ui::draw(frame, &mut app);
                if let Some(console) = &console {
                    console.adapt(frame.buffer_mut());
                }
            })
            .map(|_| ());
        if sync {
            terminal.backend_mut().execute(EndSynchronizedUpdate)?;
        }
        drawn?;

        match mouse_at.filter(|_| shapes_pointer && app.mouse_capture) {
            Some(pos) => show_pointer(pointer_shape(&app, pos)),
            None => reset_pointer(),
        }

        // Redraw more often while a Copy/Move is running, so its progress
        // bar moves smoothly,
        // and a picture being prepared shows up as soon as it's ready.
        let poll_timeout = if app.image_preview.is_loading() {
            30
        } else if app.reading_in_background() {
            50
        } else if app.job.is_some() {
            100
        } else if app.git_pending() {
            // Markers show up as soon as git is done.
            50
        } else {
            200
        };
        // No later than a flash message is due to go, to redraw without it.
        let poll_timeout = app.flash_left(Instant::now()).map_or(poll_timeout, |left| {
            poll_timeout.min(left.as_millis() as u64 + 1)
        });
        if event::poll(Duration::from_millis(poll_timeout))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    handle_key(&mut app, key.code, key.modifiers)?;
                }
                Event::Mouse(mouse) => {
                    mouse_at = Some(Position::new(mouse.column, mouse.row));
                    handle_mouse(&mut app, mouse)?;
                }
                Event::Paste(text) => handle_paste(&mut app, &text),
                _ => {}
            }
        }
        app.sync_preview_scroll();
        app.reap_finished_children();
        app.poll_job()?;
        app.poll_git_op();
        app.poll_git();
        app.poll_archive()?;
        app.auto_refresh(std::time::Instant::now());

        if let Some(request) = app.external_request.take() {
            run_external(terminal, request, &mut app, should_exit)?;
            // The pointer went back to the terminal's; where the mouse is
            // now is anyone's guess until it moves.
            mouse_at = None;
            // The suspend/resume path below re-applies mouse capture to
            // match `app.mouse_capture` on its own; keep this in sync so
            // the check above doesn't redundantly re-toggle it.
            mouse_capture_applied = app.mouse_capture;
        }
    }

    // Kitty keeps pictures in its memory until told otherwise.
    if let Some(delete) = app.image_preview.close() {
        let _ = write_raw(terminal, &delete);
    }
    app.cancel_job_and_wait();
    app.save_state();
    Ok(app.damaged_file.take())
}

/// Writes an escape sequence through the backend ratatui draws with, so it
/// can't land in the middle of a frame.
fn write_raw(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, text: &str) -> io::Result<()> {
    use io::Write as _;
    let backend = terminal.backend_mut();
    backend.write_all(text.as_bytes())?;
    io::Write::flush(backend)
}

/// A paste then arrives as one `Event::Paste` instead of a stream of key
/// presses: the editor gets it as a single undoable insert, and a newline in
/// it can't run a half-typed command line. Best-effort: a terminal (or the
/// legacy Windows console) that doesn't do it just goes on typing the text.
fn enable_bracketed_paste() {
    let _ = io::stdout().execute(EnableBracketedPaste);
}

fn set_mouse_capture(enabled: bool) -> Result<()> {
    if enabled {
        io::stdout()
            .execute(EnableMouseCapture)
            .context("EnableMouseCapture")?;
    } else {
        reset_pointer();
        // Best-effort, like restore_terminal()'s disable: on Windows,
        // crossterm errors ("Initial console modes not set") disabling
        // mouse capture that was never enabled in this session (e.g.
        // "Capture mouse" was already off at startup) — there's nothing to
        // actually undo in that case, and it shouldn't be fatal.
        let _ = io::stdout().execute(DisableMouseCapture);
    }
    Ok(())
}

/// Suspends the TUI, runs an external program (pager/editor/shell command),
/// and restores the TUI once it exits.
fn run_external(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    request: ExternalRequest,
    app: &mut App,
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] should_exit: &AtomicBool,
) -> Result<()> {
    match request {
        ExternalRequest::View(path) => {
            let default_pager = if cfg!(windows) { "notepad" } else { "less" };
            run_pager_or_editor(terminal, "PAGER", default_pager, &path, app).map(|_| ())
        }
        ExternalRequest::Edit(path) => {
            run_pager_or_editor(terminal, "EDITOR", default_editor(), &path, app).map(|_| ())
        }
        ExternalRequest::RenameSelected {
            list_file,
            dir,
            names,
        } => {
            let editor_ok =
                run_pager_or_editor(terminal, "EDITOR", default_editor(), &list_file, app)?;
            app.finish_bulk_rename(&list_file, dir, &names, editor_ok);
            Ok(())
        }
        ExternalRequest::Shell { command, cwd } => run_shell_command(terminal, &command, &cwd, app),
        ExternalRequest::RevealTerminal => {
            reveal_terminal(terminal, app)?;
            // Whatever was run there may have changed the repo.
            app.refresh_git();
            Ok(())
        }
        #[cfg(target_os = "linux")]
        ExternalRequest::ShowImage(path) => show_tty_image(terminal, &path, app, should_exit),
    }
}

/// Shows an image full-screen on the tty (see `tty_image`) until Esc, `q`,
/// Ctrl+C or a termination signal, also across switches to other consoles
/// and back. Left/Right step through the other images in the active pane,
/// in its listing order, moving its cursor along so Esc lands on the last
/// one shown. The TUI stays in raw mode, so keys still arrive as crossterm
/// events; it only needs a full redraw once the console is back.
#[cfg(target_os = "linux")]
fn show_tty_image(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    path: &Path,
    app: &mut App,
    should_exit: &AtomicBool,
) -> Result<()> {
    let shown = tty_image::decode(path).and_then(|picture| {
        let mut screen = tty_image::Screen::open()?;
        screen.draw(&picture)?;
        Ok(screen)
    });
    let mut screen = match shown {
        Ok(screen) => screen,
        Err(err) => {
            app.set_error(format!("Cannot show image: {err:#}"));
            return Ok(());
        }
    };
    // The next picture, decoded on another thread so console switches and
    // Esc are still answered meanwhile: its index, the direction (to go on
    // past a file that fails to decode) and where the result arrives.
    let mut decoding: Option<Decoding> = None;
    let closed: Result<()> = loop {
        if should_exit.load(Ordering::Relaxed) {
            break Ok(());
        }
        // Console switches wait for us, so answer them before anything else.
        if let Err(err) = screen.follow_console_switches() {
            break Err(err);
        }
        if let Some((idx, forward, rx)) = &decoding {
            let (idx, forward) = (*idx, *forward);
            match rx.try_recv() {
                Ok(Ok(picture)) => {
                    decoding = None;
                    if let Err(err) = screen.draw(&picture) {
                        break Err(err);
                    }
                    app.active_pane().selected = idx;
                }
                Ok(Err(_)) => {
                    let pane = app.active_pane();
                    decoding = next_image(&pane.entries, idx, forward)
                        .map(|next| decode_in_background(pane, next, forward));
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => decoding = None,
            }
        }
        let timeout = if decoding.is_some() { 30 } else { 100 };
        let key = match event::poll(Duration::from_millis(timeout))
            .and_then(|ready| ready.then(event::read).transpose())
        {
            Ok(Some(Event::Key(key))) if key.kind == KeyEventKind::Press => key,
            Ok(_) => continue,
            Err(err) => break Err(err.into()),
        };
        let forward = match key.code {
            KeyCode::Esc | KeyCode::Char('q') => break Ok(()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break Ok(()),
            KeyCode::Right => true,
            KeyCode::Left => false,
            _ => continue,
        };
        // One step at a time: presses during a decode are dropped, not
        // queued up to fire one after another once it's done.
        if decoding.is_none() {
            let pane = app.active_pane();
            decoding = next_image(&pane.entries, pane.selected, forward)
                .map(|next| decode_in_background(pane, next, forward));
        }
    };
    // A decode still running finishes on its own; its result is dropped.
    drop(screen);
    if let Err(err) = closed {
        app.set_error(format!("Image viewer closed: {err:#}"));
    }
    terminal.clear()?;
    Ok(())
}

#[cfg(target_os = "linux")]
type Decoding = (usize, bool, mpsc::Receiver<Result<image::RgbImage>>);

#[cfg(target_os = "linux")]
fn decode_in_background(pane: &pane::Pane, idx: usize, forward: bool) -> Decoding {
    let path = pane.entry_path(&pane.entries[idx]);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(tty_image::decode(&path));
    });
    (idx, forward, rx)
}

/// The nearest image file after (or before) `from` in `entries`, without
/// wrapping around.
#[cfg(target_os = "linux")]
fn next_image(entries: &[pane::Entry], from: usize, forward: bool) -> Option<usize> {
    let is_image = |&idx: &usize| {
        let entry: &pane::Entry = &entries[idx];
        !entry.is_dir && preview::is_image(&entry.name)
    };
    if forward {
        (from + 1..entries.len()).find(is_image)
    } else {
        (0..from).rev().find(is_image)
    }
}

fn default_editor() -> &'static str {
    if cfg!(windows) { "notepad" } else { "vi" }
}

/// Returns whether the program ran and exited successfully.
fn run_pager_or_editor(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    env_var: &str,
    default_program: &str,
    path: &Path,
    app: &mut App,
) -> Result<bool> {
    // $EDITOR/$PAGER may be a full command line (e.g. "omarchy-launch-editor
    // --inline"), not just a bare program name, so parse it like a shell would.
    let command_line = env::var(env_var).unwrap_or_else(|_| default_program.to_string());
    let mut parts =
        shell_words::split(&command_line).unwrap_or_else(|_| vec![command_line.clone()]);
    if parts.is_empty() {
        parts.push(default_program.to_string());
    }
    let program = parts.remove(0);
    let args = parts;

    restore_terminal();
    let status = Command::new(&program).args(&args).arg(path).status();
    enable_raw_mode().context("enable_raw_mode")?;
    io::stdout()
        .execute(EnterAlternateScreen)
        .context("EnterAlternateScreen")?;
    set_mouse_capture(app.mouse_capture)?;
    enable_bracketed_paste();
    terminal.clear()?;

    let succeeded = matches!(&status, Ok(status) if status.success());
    match status {
        Ok(status) if !status.success() => {
            app.set_error(format!("{program} exited with {status}"));
        }
        Err(err) => {
            app.set_error(format!("Failed to launch {program}: {err}"));
        }
        Ok(_) => {}
    }

    app.left.reload()?;
    app.right.reload()?;
    Ok(succeeded)
}

/// Runs a shell command line (Norton Commander's built-in command prompt),
/// pausing for a keypress afterward so the user can read its output before
/// the TUI redraws over it.
fn run_shell_command(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    command: &str,
    cwd: &Path,
    app: &mut App,
) -> Result<()> {
    let (shell, shell_flag) = if cfg!(windows) {
        (
            env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string()),
            "/C",
        )
    } else {
        (
            env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string()),
            "-c",
        )
    };
    let wait = app.wait_after_shell_command;

    restore_terminal();
    println!("$ {command}");
    let mut cmd = Command::new(&shell);
    cmd.arg(shell_flag);
    #[cfg(windows)]
    {
        // cmd.exe parses its own quotes out of the raw command line, so the
        // quotes app.rs puts around an executable name must reach it
        // untouched. `.arg()` would otherwise backslash-escape them for
        // CreateProcess, leaving cmd.exe looking at `\"name\"` and failing
        // to find the program.
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(command);
    }
    #[cfg(not(windows))]
    {
        cmd.arg(command);
    }
    let status = cmd.current_dir(cwd).status();

    if wait {
        match &status {
            Ok(status) if !status.success() => println!("\n[exited with {status}]"),
            Err(err) => println!("\n[failed to launch {shell}: {err}]"),
            Ok(_) => {}
        }
        println!("\nPress Enter to continue...");
        let mut discard = String::new();
        let _ = io::stdin().read_line(&mut discard);
    }

    enable_raw_mode().context("enable_raw_mode")?;
    io::stdout()
        .execute(EnterAlternateScreen)
        .context("EnterAlternateScreen")?;
    set_mouse_capture(app.mouse_capture)?;
    enable_bracketed_paste();
    terminal.clear()?;

    match status {
        Ok(status) if !status.success() => {
            app.set_error(format!("Command exited with {status}"));
        }
        Err(err) => {
            app.set_error(format!("Failed to launch {shell}: {err}"));
        }
        Ok(_) => {}
    }

    app.left.reload()?;
    app.right.reload()?;
    Ok(())
}

/// Ctrl+O: reveals the real terminal underneath the panels — the same
/// screen that one-off shell commands print to — so its scrollback is
/// visible again, without spawning anything. Pressing Ctrl+O (or Esc)
/// again toggles back. Raw mode stays on throughout, so this is just an
/// alternate-screen flip, not a full terminal suspend/resume.
///
/// Deliberately draws nothing here: anything printed to this (primary)
/// screen becomes permanent scrollback once later output scrolls past it,
/// so even a "toast" hint ends up baked in as a stray line per use. Classic
/// Norton Commander doesn't overlay anything on the revealed screen either.
fn reveal_terminal(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &App) -> Result<()> {
    // Mouse capture would otherwise intercept the wheel instead of letting
    // the terminal scroll its own native scrollback, defeating the point.
    // Best-effort, like set_mouse_capture()'s disable branch: on Windows,
    // crossterm errors disabling mouse capture that was never enabled in
    // this session, which isn't fatal — it's already off either way.
    reset_pointer();
    let _ = io::stdout().execute(DisableMouseCapture);
    io::stdout()
        .execute(LeaveAlternateScreen)
        .context("LeaveAlternateScreen")?;

    loop {
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            let is_ctrl_o =
                key.code == KeyCode::Char('o') && key.modifiers.contains(KeyModifiers::CONTROL);
            if is_ctrl_o || key.code == KeyCode::Esc {
                break;
            }
        }
    }

    io::stdout()
        .execute(EnterAlternateScreen)
        .context("EnterAlternateScreen")?;
    set_mouse_capture(app.mouse_capture)?;
    terminal.clear()?;
    Ok(())
}

/// Which pane (if any) a screen position falls in, based on the areas
/// recorded during the last drawn frame.
fn side_at(app: &App, column: u16, row: u16) -> Option<app::Side> {
    let pos = Position::new(column, row);
    if app.left_pane_area.contains(pos) {
        Some(app::Side::Left)
    } else if app.right_pane_area.contains(pos) {
        Some(app::Side::Right)
    } else {
        None
    }
}

/// Mouse support: the wheel scrolls the list under it (or the quick-view
/// preview, if that's what's showing there) without moving its cursor,
/// clicking an F-key bar tile does whatever pressing that key would do and
/// clicking a pane works its rows and headers (see `click_pane`).
/// With a dialog or help open, only a click on the dialog does something
/// (see `click_dialog`), matching how `handle_key` gives them the keyboard;
/// with the pulldown menu open, the wheel scrolls it and a click picks an
/// item or closes it.
fn handle_mouse(app: &mut App, mouse: MouseEvent) -> Result<()> {
    // A flash message goes with the next click — before it's handled, as
    // the click may well bring the next.
    if matches!(mouse.kind, MouseEventKind::Down(_)) {
        app.flash = None;
    }
    // A left click brings scrolled lists back to following their cursors
    // (a right one only marks, in the view as it is).
    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
        app.end_wheel_scroll();
    }
    if app.error_dialog.is_some()
        || app.job_visible
        || app.archive_load.is_some()
        || app.help_open
        || app.logs_open
        || app.about_open
        || app.dialog_is_settings()
        || !matches!(app.dialog, Dialog::None)
    {
        end_split_drag(app);
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            click_dialog(app, Position::new(mouse.column, mouse.row))?;
        }
        return Ok(());
    }

    if drag_split(app, mouse) {
        return Ok(());
    }

    if app.editor.is_some() && !app.menu_open && handle_editor_mouse(app, mouse)? {
        return Ok(());
    }

    if !app.menu_open && preview_mouse(app, mouse) {
        return Ok(());
    }

    match mouse.kind {
        // An open menu takes the wheel, wherever the pointer is, as it takes
        // the arrows: it scrolls if it's taller than the screen.
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if app.menu_open => {
            if !app.debounced_scroll() {
                app.menu_wheel(mouse.kind == MouseEventKind::ScrollDown);
            }
        }
        // The wheel scrolls what's under it — the quick view, or a list
        // (either pane's) without its cursor — and leaves the keyboard and
        // the active pane as they are.
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            if app.debounced_scroll() {
                return Ok(());
            }
            if let Some(side) = side_at(app, mouse.column, mouse.row) {
                // With the quick view on, the side other than the active
                // one shows it instead of a second list.
                let down = mouse.kind == MouseEventKind::ScrollDown;
                if app.quick_view && side != app.active {
                    for _ in 0..app::WHEEL_LINES {
                        if down {
                            app.scroll_preview_down();
                        } else {
                            app.scroll_preview_up();
                        }
                    }
                } else {
                    app.wheel_pane(side, down);
                }
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            handle_mouse_click(app, mouse.column, mouse.row)?
        }
        MouseEventKind::Down(MouseButton::Right) if !app.menu_open => {
            click_pane(app, Position::new(mouse.column, mouse.row), true)?
        }
        _ => {}
    }
    Ok(())
}

/// The pointer's shape at `pos`, by what a click there would do — in the
/// same order `handle_mouse` looks: the divider while it's dragged; with a
/// dialog open only its buttons, fields and switches; the menu bar and the
/// open menu's enabled items; the divider; the editor's text and the
/// command line's (text), the editor's title path; the F-key bar; a pane's
/// column headers and title path, or the quick view's. File rows keep the
/// arrow: they're the list, not buttons.
fn pointer_shape(app: &App, pos: Position) -> Pointer {
    let on = |rect: &ratatui::layout::Rect| rect.contains(pos);
    let hand_if = |hit: bool| if hit { Pointer::Hand } else { Pointer::Default };
    if app.split_drag.is_some() {
        return Pointer::ColResize;
    }
    if app.error_dialog.is_some()
        || app.job_visible
        || app.archive_load.is_some()
        || app.help_open
        || app.logs_open
        || app.about_open
        || app.dialog_is_settings()
        || !matches!(app.dialog, Dialog::None)
    {
        return match app.dialog_tiles.iter().find(|(rect, _)| on(rect)) {
            // Typed into, like the editor.
            Some((_, DialogHit::Field)) => Pointer::Text,
            Some(_) => Pointer::Hand,
            None => Pointer::Default,
        };
    }
    if app.menu_bar_tiles.iter().any(|(rect, _)| on(rect)) {
        return Pointer::Hand;
    }
    if app.menu_open {
        let items = app.menu_bar()[app.menu_category].items;
        return hand_if(app.menu_item_tiles.iter().any(|&(rect, idx)| {
            on(&rect)
                && items
                    .get(idx)
                    .is_some_and(|&action| app.action_enabled(action))
        }));
    }
    if on(&app.split_handle) {
        return Pointer::ColResize;
    }
    if app.editor.is_some() {
        if on(&app.editor_text_area) {
            return Pointer::Text;
        }
        if on(&app.editor_title) {
            return Pointer::Hand;
        }
    }
    if app.fn_key_tiles.iter().any(|(rect, _)| on(rect)) {
        return Pointer::Hand;
    }
    if let Some((area, _)) = app.command_line_hit
        && on(&area)
        && app.command_line_has_keyboard()
    {
        return Pointer::Text;
    }
    let Some(side) = side_at(app, pos.x, pos.y) else {
        return Pointer::Default;
    };
    if app.quick_view && side != app.active {
        return hand_if(on(&app.preview_title));
    }
    let hits = app.pane_hits(side);
    hand_if(on(&hits.title) || hits.headers.iter().any(|(rect, _)| on(rect)))
}

/// The divider between the two sides (see `App::split_handle`): a press on
/// it takes hold of it, a drag moves it, drawn as it goes, and letting go
/// keeps it there for the next start. A double click on it puts it back in
/// the middle, kept as well (as Options > Equal Panes). Returns whether
/// the event was the divider's — then it does nothing else (no row gets
/// picked).
fn drag_split(app: &mut App, mouse: MouseEvent) -> bool {
    let pos = Position::new(mouse.column, mouse.row);
    if app.split_reset_held {
        // The rest of the double click, up to the release.
        match mouse.kind {
            MouseEventKind::Drag(_) => return true,
            MouseEventKind::Up(_) => {
                app.split_reset_held = false;
                return true;
            }
            _ => app.split_reset_held = false,
        }
    }
    match (mouse.kind, app.split_drag) {
        (MouseEventKind::Drag(MouseButton::Left), Some(grab)) => {
            app.split_last_press = None;
            let (left, right) = (app.left_pane_area, app.right_pane_area);
            let panes = ratatui::layout::Rect {
                width: left.width + right.width,
                ..left
            };
            let border = mouse.column.saturating_sub(grab);
            app.split = ui::split_at(panes, border);
            true
        }
        (MouseEventKind::Up(_), Some(_)) => {
            end_split_drag(app);
            true
        }
        (MouseEventKind::Down(MouseButton::Left), None)
            if !app.menu_open && app.split_handle.contains(pos) =>
        {
            app.last_click = None;
            let now = Instant::now();
            let double = app.split_last_press.is_some_and(|(at, column)| {
                column == mouse.column && now.duration_since(at) <= DOUBLE_CLICK
            });
            if double {
                app.split_last_press = None;
                app.split_reset_held = true;
                app.set_split(app::EQUAL_SPLIT);
            } else {
                app.split_last_press = Some((now, mouse.column));
                app.split_drag = Some(mouse.column - app.split_handle.x);
            }
            true
        }
        // A press without the release before it (let go outside the
        // window): the drag ended there.
        (MouseEventKind::Down(_), Some(_)) => {
            end_split_drag(app);
            false
        }
        _ => app.split_drag.is_some(),
    }
}

/// Lets go of the divider, if it's held, keeping where it went.
fn end_split_drag(app: &mut App) {
    if app.split_drag.take().is_some() {
        app.set_split(app.split);
    }
}

/// Two clicks on the same row of a pane this close together are a double
/// click: the second opens it, as Enter would.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// A click on a pane gives it the keyboard, as Tab would: the quick view
/// beside the list too, which takes nothing else but a click on the path
/// in its title, which goes to the clipboard. On a row the cursor goes
/// there, and a second click on the same row soon after opens it, as Enter
/// does (without running what's typed on the command line) — a text file
/// for editing, as F4 does (see `open_clicked`); a right click tags the
/// row, as Insert does, but leaves the cursor where it was — in the
/// Changes view it does nothing. A column header sorts by
/// its column, and again the other way (Name, while sorted by type, turns
/// that sort around); the path in the top border goes to
/// the clipboard.
fn click_pane(app: &mut App, pos: Position, right: bool) -> Result<()> {
    let Some(side) = side_at(app, pos.x, pos.y) else {
        return Ok(());
    };
    if app.quick_search.is_some() {
        app.end_quick_search();
    }
    if app.quick_view && side != app.active {
        app.preview_focus = true;
        app.last_click = None;
        // The path in its title goes to the clipboard.
        if !right && app.preview_title.contains(pos) {
            app.copy_preview_title_path();
        }
        return Ok(());
    }
    app.active = side;
    app.preview_focus = false;
    let hits = app.pane_hits(side);
    let header = hits.headers.iter().find(|(rect, _)| rect.contains(pos));
    if let Some(&(_, key)) = header.filter(|_| !right) {
        app.last_click = None;
        // Sorted by type, Name's header is the type's (see `PaneHits`):
        // it turns that sort around, and sorting by name again is the
        // Left/Right menu's.
        return app.run_action(Action::Pane(side, menu::PaneItem::Sort(key)));
    }
    if !right && hits.title.contains(pos) {
        app.last_click = None;
        app.copy_title_path(side);
        return Ok(());
    }
    let Some(row) = hits.row_at(pos) else {
        app.last_click = None;
        return Ok(());
    };
    let column = pos.x - hits.rows.x;
    let pane = app.pane_mut(side);
    if right {
        if !pane.in_changes() {
            pane.toggle_mark_at(row);
        }
        app.last_click = None;
        return Ok(());
    }
    pane.select_row(row);
    // The tree's triangle (two cells, after two per level) opens or closes
    // its directory, and starts no double click.
    if !pane.in_changes()
        && let Some(entry) = pane.entries.get(row)
        && pane.tree_active()
        && entry.is_dir
        && entry.name != ".."
        && usize::from(column / 2) == entry.depth
    {
        app.last_click = None;
        if let Err(message) = app.pane_mut(side).toggle_expanded_at(row) {
            app.set_error(message);
        }
        return Ok(());
    }
    let now = Instant::now();
    let double = app.last_click.is_some_and(|(at, at_side, at_row)| {
        at_side == side && at_row == row && now.duration_since(at) <= DOUBLE_CLICK
    });
    if double {
        // A third click starts over rather than opening what this opens.
        app.last_click = None;
        app.open_clicked()?;
    } else {
        app.last_click = Some((now, side, row));
    }
    Ok(())
}

/// The mouse on the quick view's text: a press gives the quick view the
/// keyboard and starts a selection there (Shift+press stretches the one
/// there is; a double click selects a word), a drag stretches it, and
/// letting go ends the drag. Returns whether the event was the quick
/// view's — the rest is handled as usual (the wheel, its title, a list).
fn preview_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    let pos = Position::new(mouse.column, mouse.row);
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left)
            if app.quick_view && app.preview_text_area.contains(pos) =>
        {
            if app.quick_search.is_some() {
                app.end_quick_search();
            }
            app.preview_focus = true;
            app.last_click = None;
            let now = Instant::now();
            let extend = mouse.modifiers.contains(KeyModifiers::SHIFT);
            let double = !extend
                && app.preview_last_click.is_some_and(|(at, at_pos)| {
                    at_pos == pos && now.duration_since(at) <= DOUBLE_CLICK
                });
            // A third click starts over.
            app.preview_last_click = (!double).then_some((now, pos));
            app.preview_press(pos, extend, double);
            true
        }
        MouseEventKind::Drag(MouseButton::Left) if app.preview_selecting => {
            app.preview_drag(pos);
            true
        }
        MouseEventKind::Up(MouseButton::Left) if app.preview_selecting => {
            app.preview_selecting = false;
            true
        }
        _ => false,
    }
}

/// The mouse while editing: the wheel over the editor scrolls it, a click in
/// its text gives it the keyboard and places its cursor (Shift+click or a
/// drag selects), elsewhere on it just gives it the keyboard, a click in the
/// file list beside it gives the keyboard to the list and works its rows
/// (see `click_pane`), the menu bar opens the menu, and with the editor's
/// keyboard an F-key tile does what that key does there (nothing, for the
/// dimmed ones); the path in its title goes to the clipboard.
/// Returns `false` for what's handled as if no editor were open: the wheel
/// over the list, and with the list's keyboard the F-key bar.
fn handle_editor_mouse(app: &mut App, mouse: MouseEvent) -> Result<bool> {
    let pos = Position::new(mouse.column, mouse.row);
    let area = app.editor_text_area;
    // Where in the text a press or drag lands, held to the text area so a
    // drag past its edge selects up to it.
    let column = mouse
        .column
        .clamp(area.x, area.right().saturating_sub(1).max(area.x));
    let row = mouse
        .row
        .clamp(area.y, area.bottom().saturating_sub(1).max(area.y));
    let (row, x) = ((row - area.y) as usize, (column - area.x) as usize);
    let list_area = match app.active {
        app::Side::Left => app.left_pane_area,
        app::Side::Right => app.right_pane_area,
    };
    match mouse.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            if !app.editor_area.contains(pos) {
                return Ok(false);
            }
            if app.debounced_scroll() {
                return Ok(true);
            }
            let rows = app::WHEEL_LINES as isize;
            let rows = if mouse.kind == MouseEventKind::ScrollUp {
                -rows
            } else {
                rows
            };
            if let Some(editor) = &mut app.editor {
                editor.scroll_view(rows);
            }
        }
        MouseEventKind::Down(MouseButton::Left) if area.contains(pos) => {
            app.set_list_focus(false);
            let extend = mouse.modifiers.contains(KeyModifiers::SHIFT);
            if let Some(editor) = &mut app.editor
                && editor.find.is_none()
            {
                editor.click(row, x, extend);
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if app.list_focus {
                return Ok(false);
            }
            if let Some(editor) = &mut app.editor
                && editor.find.is_none()
            {
                editor.click(row, x, true);
            }
        }
        MouseEventKind::Down(button @ (MouseButton::Left | MouseButton::Right))
            if list_area.contains(pos) =>
        {
            app.set_list_focus(true);
            click_pane(app, pos, button == MouseButton::Right)?;
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if click_menu_bar(app, pos) {
                return Ok(true);
            }
            let tile = app.fn_key_tiles.iter().find(|(rect, _)| rect.contains(pos));
            match tile {
                Some(_) if app.list_focus => return Ok(false),
                Some(&(_, action)) => app.click_editor_fn_key(action)?,
                // The path in its title, to the clipboard.
                None if app.editor_title.contains(pos) => {
                    app.set_list_focus(false);
                    app.copy_editor_title_path();
                }
                // Its border, title or status row.
                None if app.editor_area.contains(pos) => app.set_list_focus(false),
                None => {}
            }
        }
        _ => {}
    }
    Ok(true)
}

/// A click on the dialog on top: a button does what Enter on it would, the
/// text field takes the keyboard, a radio choice or a side of a settings
/// switch gets picked. Anywhere else, even outside the dialog, does nothing:
/// a dialog closes only by its buttons or keys.
fn click_dialog(app: &mut App, pos: Position) -> Result<()> {
    let Some(&(_, hit)) = app.dialog_tiles.iter().find(|(rect, _)| rect.contains(pos)) else {
        return Ok(());
    };
    // The same order `handle_key` gives the keyboard in.
    if app.error_dialog.is_some() {
        if let DialogHit::Button(_) = hit {
            app.error_dialog = None;
        }
        return Ok(());
    }
    if app.archive_load.is_some() {
        if let DialogHit::Button(_) = hit {
            app.cancel_archive_load();
        }
        return Ok(());
    }
    if app.job_visible {
        if let DialogHit::Button(idx) = hit {
            app.job_cancel_focused = idx == 1;
            app.activate_job_button();
        }
        return Ok(());
    }
    // The box drawn on top: the logs over help.
    if app.help_open || app.logs_open {
        match hit {
            DialogHit::Page(page) if app.help_open => app.help_page = page,
            DialogHit::Close if app.logs_open => app.logs_open = false,
            DialogHit::Close => app.help_open = false,
            _ => {}
        }
        return Ok(());
    }
    if app.about_open {
        if let DialogHit::Button(_) = hit {
            app.about_open = false;
        }
        return Ok(());
    }
    match (&mut app.dialog, hit) {
        (Dialog::Settings { .. }, DialogHit::Button(0)) => app.settings_save(),
        (Dialog::Settings { .. }, DialogHit::Button(_)) => app.settings_cancel(),
        (
            Dialog::Settings {
                selected, button, ..
            },
            DialogHit::Setting { row, side },
        ) => {
            *selected = row;
            *button = None;
            if side == 0 {
                app.settings_select_left();
            } else {
                app.settings_select_right();
            }
        }
        (Dialog::UnsavedChanges { focused, .. }, DialogHit::Button(idx)) => {
            *focused = idx;
            app.activate_unsaved_button();
        }
        (Dialog::Pack(pack), DialogHit::Choice(idx)) => {
            if let Some(&format) = archive::Format::PACKABLE.get(idx) {
                pack.set_format(format);
                pack.editing = false;
                pack.on_format = true;
            }
        }
        (_, DialogHit::Field) => {
            if let Dialog::Pack(pack) = &mut app.dialog {
                pack.on_format = false;
            }
            app.focus_dialog_field();
        }
        (_, DialogHit::Button(idx)) => {
            app.dialog_cancel_focused = idx == 1;
            if app.dialog_has_field() {
                app.focus_dialog_buttons();
                app.activate_dialog_button()?;
            } else if app.dialog_cancel_focused {
                app.cancel_dialog();
            } else {
                app.confirm_dialog()?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A click on a menu bar title opens that menu, whether or not one is
/// already open (it then switches to it). Returns whether it was on one.
fn click_menu_bar(app: &mut App, pos: Position) -> bool {
    let category = app
        .menu_bar_tiles
        .iter()
        .find(|(rect, _)| rect.contains(pos))
        .map(|&(_, category)| category);
    if let Some(category) = category {
        app.open_menu_at(category);
    }
    category.is_some()
}

fn handle_mouse_click(app: &mut App, column: u16, row: u16) -> Result<()> {
    let pos = Position::new(column, row);

    // A click in quick search's box leaves it be; anywhere else ends the
    // search, then does what it does.
    if app.quick_search.is_some() {
        if app.quick_search_box.contains(pos) {
            return Ok(());
        }
        app.end_quick_search();
    }

    if click_menu_bar(app, pos) {
        return Ok(());
    }

    if app.menu_open {
        let item = app
            .menu_item_tiles
            .iter()
            .find(|(rect, _)| rect.contains(pos))
            .map(|&(_, idx)| idx);
        if let Some(idx) = item {
            let action = app.menu_bar()[app.menu_category].items[idx];
            if app.action_enabled(action) {
                app.menu_item = idx;
                app.confirm_menu_selection()?;
            }
        } else {
            // Clicked outside the bar and the dropdown: dismiss it, same
            // as clicking away from a menu does in any GUI.
            app.close_menu();
        }
        return Ok(());
    }

    let clicked = app
        .fn_key_tiles
        .iter()
        .find(|(rect, _)| rect.contains(pos))
        .map(|(_, action)| *action);
    match clicked {
        Some(Some(Action::View)) if app.preview_f3_finds_next() => app.preview_find_next(true),
        Some(action) if app.press_preview_fn_key(action) => {}
        Some(Some(action)) => app.run_action(action)?,
        Some(None) => app.open_menu(),
        None if app.click_command_line(pos) => {}
        None => click_pane(app, pos, false)?,
    }
    Ok(())
}

/// Text the terminal pasted in one go (see `enable_bracketed_paste`): into
/// the editor (lines and all), a dialog's field, quick search or the command
/// line — whichever would get it typed. Nothing is ever run by a paste: a
/// one-line field takes just the first line (see `first_pasted_line`), and
/// says so when that left the rest out.
fn handle_paste(app: &mut App, text: &str) {
    if app.error_dialog.is_some()
        || app.job_visible
        || app.archive_load.is_some()
        || app.help_open
        || app.logs_open
        || app.about_open
        || app.menu_open
        || app.dialog_is_settings()
    {
        return;
    }
    if !app.dialog_has_field() && !matches!(app.dialog, Dialog::None) {
        return;
    }
    if app.editor_has_focus() && !app.dialog_has_field() {
        app.editor_paste(text);
        return;
    }
    let (line, count) = first_pasted_line(text);
    for c in line.chars() {
        if app.dialog_has_field() {
            app.dialog_field_insert(c);
        } else if app.quick_search.is_some() {
            app.quick_search_push(c);
        } else {
            app.command_line_push(c);
        }
    }
    if count > 1 {
        app.set_notice(format!(
            "Pasted 1 of {count} lines: only the first goes into a one-line field"
        ));
    }
}

/// What a paste leaves for a one-line field: its first line, without the
/// line break a copied line usually ends with, tabs as spaces and other
/// control characters dropped — and how many lines it had.
fn first_pasted_line(text: &str) -> (String, usize) {
    let text = text.trim_end_matches(['\n', '\r']);
    let count = text.replace("\r\n", "\n").split(['\n', '\r']).count();
    let line = text
        .split(['\n', '\r'])
        .next()
        .unwrap_or("")
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    (line, count)
}

fn handle_key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Result<()> {
    // A flash message goes with the next key, as it does with a click.
    app.flash = None;
    // Lists scrolled by the wheel go back to following their cursors.
    app.end_wheel_scroll();
    if app.error_dialog.is_some() {
        app.error_dialog = None;
        return Ok(());
    }

    // "Reading archive…" until the index is there; Esc (or Enter on its
    // Cancel) gives up on it, and F10 or Ctrl+Q gives up on it to quit.
    if app.archive_load.is_some() {
        let quit = code == KeyCode::F(10)
            || (code == KeyCode::Char('q') && modifiers.contains(KeyModifiers::CONTROL));
        if quit || matches!(code, KeyCode::Esc | KeyCode::Enter) {
            app.cancel_archive_load();
        }
        if quit {
            app.run_action(Action::Quit)?;
        }
        return Ok(());
    }

    // The Copy/Move progress window sits on top of everything until it's
    // sent to the background (Esc, or its Background button).
    if app.job_visible {
        match code {
            KeyCode::Esc => app.hide_job(),
            KeyCode::Left | KeyCode::Right | KeyCode::Tab => app.toggle_job_focus(),
            KeyCode::Enter => app.activate_job_button(),
            _ => {}
        }
        return Ok(());
    }

    if app.help_open {
        match code {
            KeyCode::Left => app.help_page = app.help_page.saturating_sub(1),
            KeyCode::Right => app.help_page = (app.help_page + 1).min(ui::HELP_PAGE_COUNT - 1),
            _ => app.help_open = false,
        }
        return Ok(());
    }

    if app.logs_open {
        app.logs_open = false;
        return Ok(());
    }

    if app.about_open {
        app.about_open = false;
        return Ok(());
    }

    if app.dialog_is_settings() {
        match code {
            KeyCode::Up => app.settings_move_up(),
            KeyCode::Down => app.settings_move_down(),
            KeyCode::Tab => app.settings_tab(true),
            KeyCode::BackTab => app.settings_tab(false),
            KeyCode::Left | KeyCode::Right if app.settings_button_focused() => {
                app.settings_other_button()
            }
            KeyCode::Char(' ') => app.settings_toggle_selected(),
            KeyCode::Left => app.settings_select_left(),
            KeyCode::Right => app.settings_select_right(),
            KeyCode::Enter => app.settings_enter(),
            KeyCode::Esc | KeyCode::F(9) => app.settings_cancel(),
            _ => {}
        }
        return Ok(());
    }

    // Pack's format row, between its name and its buttons.
    if app.pack_dialog_key(code) {
        return Ok(());
    }
    if app.dialog_has_field() {
        match code {
            KeyCode::Esc => app.cancel_dialog(),
            KeyCode::Enter => app.activate_dialog_button()?,
            KeyCode::Up => app.focus_dialog_field(),
            KeyCode::Down => app.focus_dialog_buttons(),
            KeyCode::Left => app.dialog_field_left(),
            KeyCode::Right => app.dialog_field_right(),
            KeyCode::Home => app.dialog_field_home(),
            KeyCode::End => app.dialog_field_end(),
            KeyCode::Backspace => app.dialog_field_backspace(),
            KeyCode::Delete => app.dialog_field_delete(),
            // AltGr letters arrive in several disguises (see there).
            KeyCode::Char(c) if transfer::is_text_input(c, modifiers) => app.dialog_field_insert(c),
            _ => {}
        }
        return Ok(());
    }

    if app.dialog_is_unsaved_changes() {
        match code {
            KeyCode::Esc => app.cancel_dialog(),
            KeyCode::Left | KeyCode::BackTab => app.step_unsaved_focus(false),
            KeyCode::Right | KeyCode::Tab => app.step_unsaved_focus(true),
            KeyCode::Enter => app.activate_unsaved_button(),
            _ => {}
        }
        return Ok(());
    }

    if !matches!(app.dialog, Dialog::None) {
        match code {
            KeyCode::Esc => app.cancel_dialog(),
            KeyCode::Left | KeyCode::Right => app.toggle_dialog_focus(),
            KeyCode::Enter => {
                if app.dialog_cancel_focused {
                    app.cancel_dialog();
                } else {
                    app.confirm_dialog()?;
                }
            }
            _ => {}
        }
        return Ok(());
    }

    if app.menu_open {
        match code {
            KeyCode::Esc => app.close_menu(),
            KeyCode::Left => app.menu_left(),
            KeyCode::Right => app.menu_right(),
            KeyCode::Up => app.menu_up(),
            KeyCode::Down => app.menu_down(),
            KeyCode::Enter => app.menu_enter()?,
            KeyCode::Char(' ') => app.menu_space()?,
            KeyCode::F(9) => app.close_menu(),
            // The mnemonic letter switches category even while the menu
            // is already open (with or without Alt still held), so Alt+F
            // then Alt+O jumps straight from File to Options.
            KeyCode::Char(c) => {
                if let Some(idx) = app.menu_category_for(c) {
                    app.open_menu_at(idx);
                }
            }
            _ => {}
        }
        return Ok(());
    }

    // The editor has the keyboard while it's open — after any dialog or
    // the menu on top of it, so those still work as usual — unless a click
    // gave it to the file list beside it: then everything below is as with
    // no editor open, but Tab, which gives it back (in the editor, Tab
    // indents).
    if app.editor_has_focus() {
        return app.editor_key(code, modifiers);
    }
    if app.editor.is_some() && code == KeyCode::Tab {
        app.toggle_editor_focus();
        return Ok(());
    }

    if app.quick_search.is_some() {
        match code {
            KeyCode::Char(c)
                if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    || transfer::is_altgr_letter(c, modifiers) =>
            {
                app.quick_search_push(c);
                return Ok(());
            }
            KeyCode::Backspace => {
                app.quick_search_backspace();
                return Ok(());
            }
            KeyCode::Up => {
                app.quick_search_step(false);
                return Ok(());
            }
            KeyCode::Down => {
                app.quick_search_step(true);
                return Ok(());
            }
            KeyCode::Esc | KeyCode::Enter => {
                app.end_quick_search();
                return Ok(());
            }
            // Anything else ends the search and then does what it normally
            // does (e.g. F5 copies the entry just found).
            _ => app.end_quick_search(),
        }
    }

    // Ctrl+D with a diff in the quick view: its readable view or git's own,
    // the keyboard on either side.
    if code == KeyCode::Char('d')
        && modifiers.contains(KeyModifiers::CONTROL)
        && app.toggle_diff_view()
    {
        return Ok(());
    }

    // Find in the quick view, with the keyboard on it (Tab).
    if app.quick_view && app.preview_focus {
        if app.preview_find_bar_open() {
            if app.preview_find_key(code, modifiers) {
                return Ok(());
            }
            // With the bar open, the rest only scrolls the preview.
            if !matches!(
                code,
                KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
            ) {
                return Ok(());
            }
        } else {
            match code {
                // Hex has no find yet: said so, rather than Ctrl+F quietly
                // searching the listing behind it.
                KeyCode::Char('f')
                    if modifiers.contains(KeyModifiers::CONTROL) && app.preview_shows_hex() =>
                {
                    app.set_notice("Search in the hex view: not yet".to_string());
                    return Ok(());
                }
                // F3 Hex/Text (unless it's Find Next), F5 Goto; F4 edits as
                // in the panel, and Shift+F3 and Alt+F5 stay theirs.
                KeyCode::F(n @ (3 | 5))
                    if modifiers.is_empty()
                        && app.press_preview_fn_key(Some(if n == 3 {
                            Action::View
                        } else {
                            Action::Copy
                        })) =>
                {
                    return Ok(());
                }
                // Not a text preview: Ctrl+F is the listing's quick search,
                // as with the focus there.
                KeyCode::Char('f')
                    if modifiers.contains(KeyModifiers::CONTROL) && app.open_preview_find() =>
                {
                    return Ok(());
                }
                KeyCode::F(3) if app.preview_next_mode() => {
                    app.preview_find_next(!modifiers.contains(KeyModifiers::SHIFT));
                    return Ok(());
                }
                // The text's own selection: all of it, and a copy of it.
                // Elsewhere in the quick view they do nothing.
                KeyCode::Char('a') if modifiers.contains(KeyModifiers::CONTROL) => {
                    app.preview_select_all();
                    return Ok(());
                }
                KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => {
                    app.copy_preview_selection();
                    return Ok(());
                }
                // Go to line in text or a diff (an offset in hex); over a
                // listing Ctrl+G stays the Changes view.
                KeyCode::Char('g')
                    if modifiers.contains(KeyModifiers::CONTROL) && app.request_goto_line() =>
                {
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    // Something typed on the command line: Left/Right, Home/End and Delete
    // edit it (with the quick view's keyboard they stay the preview's).
    if !(app.quick_view && app.preview_focus) && app.command_line_key(code, modifiers) {
        return Ok(());
    }

    match code {
        KeyCode::Tab => {
            if app.quick_view {
                app.toggle_preview_focus();
            } else {
                app.toggle_active();
            }
        }
        KeyCode::Up if app.quick_view && app.preview_focus => app.scroll_preview_up(),
        KeyCode::Down if app.quick_view && app.preview_focus => app.scroll_preview_down(),
        // Sideways only without Wrap Lines; Home/End stay top and bottom.
        KeyCode::Left if app.quick_view && app.preview_focus => app.scroll_preview_sideways(false),
        KeyCode::Right if app.quick_view && app.preview_focus => app.scroll_preview_sideways(true),
        KeyCode::Up => app.active_pane().move_up(),
        KeyCode::Down => app.active_pane().move_down(),
        // Two Columns' or the tree's: with text typed, the command line
        // took them above.
        KeyCode::Left if modifiers.is_empty() => app.pane_sideways(false),
        KeyCode::Right if modifiers.is_empty() => app.pane_sideways(true),
        // Classic Norton Commander: Insert tags the entry under the cursor
        // for F5/F6/F8 to act on as a batch, and steps down so repeated
        // presses sweep through a run of files.
        KeyCode::Insert => app.active_pane().toggle_mark_selected(),
        KeyCode::Home if app.quick_view && app.preview_focus => app.scroll_preview_to_top(),
        KeyCode::End if app.quick_view && app.preview_focus => app.scroll_preview_to_bottom(),
        KeyCode::PageUp if app.quick_view && app.preview_focus => app.scroll_preview_page_up(),
        KeyCode::PageDown if app.quick_view && app.preview_focus => app.scroll_preview_page_down(),
        KeyCode::Home => app.active_pane().move_to_top(),
        KeyCode::End => app.active_pane().move_to_bottom(),
        KeyCode::PageUp => {
            let page = app.pane_page();
            app.active_pane().move_page_up(page);
        }
        KeyCode::PageDown => {
            let page = app.pane_page();
            app.active_pane().move_page_down(page);
        }
        KeyCode::Backspace => app.command_line_backspace(),
        KeyCode::Esc => app.escape(),
        // Classic Norton Commander: Enter runs whatever is typed on the
        // command line, or opens the selected entry if nothing was typed —
        // unless keyboard focus is on the quick-view preview, which has
        // nothing of its own to open.
        KeyCode::Enter => {
            let preview_has_focus = app.quick_view && app.preview_focus;
            if !app.submit_command_line() && !preview_has_focus {
                app.open_selected()?;
            }
        }
        KeyCode::F(4) if modifiers.contains(KeyModifiers::SHIFT) => {
            app.run_action(Action::NewFile)?;
        }
        KeyCode::F(8) if modifiers.contains(KeyModifiers::SHIFT) => {
            app.run_action(Action::DeletePermanently)?;
        }
        KeyCode::F(1) if modifiers.contains(KeyModifiers::ALT) => {
            app.sync_left_to_right_dir()?;
        }
        KeyCode::F(2) if modifiers.contains(KeyModifiers::ALT) => {
            app.sync_right_to_left_dir()?;
        }
        // Alt+<first letter> jumps straight to that menu category — Alt+F
        // for File, Alt+O for Options, Alt+C for Command — matching each
        // category's title rather than hardcoding the letters, so this
        // stays correct if the menu bar is ever relabeled. A Polish letter
        // AltGr typed with Alt on it isn't one: it goes on to the command
        // line below.
        KeyCode::Char(c)
            if modifiers.contains(KeyModifiers::ALT)
                && !transfer::is_altgr_letter(c, modifiers) =>
        {
            if let Some(idx) = app.menu_category_for(c) {
                app.open_menu_at(idx);
            }
        }
        KeyCode::Char('o') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.request_reveal_terminal();
        }
        // Whatever's typed on the command line stays as it is: it has no
        // Ctrl+U of its own.
        KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.run_action(Action::SwapPanels)?;
        }
        KeyCode::Char('l') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.run_action(Action::ShowLogs)?;
        }
        KeyCode::Char('f') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.run_action(Action::QuickSearch)?;
        }
        KeyCode::Char('b') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.run_action(Action::ShowProgress)?;
        }
        KeyCode::Char('g') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.run_action(Action::GitChanges)?;
        }
        // Ctrl+S is only the editor's Save; here it does nothing (rather
        // than typing an "s" on the command line).
        KeyCode::Char('s') if modifiers.contains(KeyModifiers::CONTROL) => {}
        // Some terminals (e.g. GNOME/ptyxis) intercept F10 for their own
        // menu and never forward it to us, leaving F10-only Quit
        // unreachable there. Ctrl+Q is a widely recognized "quit" shortcut
        // and gives those users a way out.
        KeyCode::Char('q') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.run_action(Action::Quit)?;
        }
        KeyCode::F(n) => {
            if let Some(fn_key) = FN_KEYS.iter().find(|k| k.key == format!("F{n}")) {
                match fn_key.action {
                    Some(action) => app.run_action(action)?,
                    None => app.open_menu(),
                }
            }
        }
        // Any other printable character is typed straight into the
        // always-visible command line, same as classic Norton Commander.
        KeyCode::Char(c) => app.command_line_push(c),
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
#[path = "main/tests.rs"]
mod tests;
