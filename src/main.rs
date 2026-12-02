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
use std::sync::atomic::{AtomicBool, Ordering};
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
    let _ = io::stdout().execute(DisableBracketedPaste);
    let _ = disable_raw_mode();
    let _ = io::stdout().execute(DisableMouseCapture);
    let _ = io::stdout().execute(LeaveAlternateScreen);
    // Hidden while drawing; on a panic nothing else would show it again.
    let _ = io::stdout().execute(crossterm::cursor::Show);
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
                Event::Mouse(mouse) => handle_mouse(&mut app, mouse)?,
                Event::Paste(text) => handle_paste(&mut app, &text),
                _ => {}
            }
        }
        app.sync_preview_scroll();
        app.reap_finished_children();
        app.poll_job()?;
        app.poll_git();
        app.poll_archive()?;
        app.auto_refresh(std::time::Instant::now());

        if let Some(request) = app.external_request.take() {
            run_external(terminal, request, &mut app, should_exit)?;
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
    let path = pane.real_dir().join(&pane.entries[idx].name);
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

/// Mouse support: wheel scrolls a pane (or the quick-view preview, if that's
/// what's showing under the pointer) by exactly one row per notch,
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

    match mouse.kind {
        // An open menu takes the wheel, wherever the pointer is, as it takes
        // the arrows: it scrolls if it's taller than the screen.
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if app.menu_open => {
            if !app.debounced_scroll() {
                app.menu_wheel(mouse.kind == MouseEventKind::ScrollDown);
            }
        }
        // Only the active pane has a visible highlight, so scrolling the
        // inactive one would move its selection with no visible feedback.
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            if app.debounced_scroll() {
                return Ok(());
            }
            if let Some(side) = side_at(app, mouse.column, mouse.row) {
                // The active side always shows the file list (whether or
                // not quick_view is on); when quick_view is on, the other
                // side shows the preview instead of a second list.
                let is_preview_side = app.quick_view && side != app.active;
                let is_list_side = side == app.active;
                let scroll_up = mouse.kind == MouseEventKind::ScrollUp;
                // Text scrolls faster per notch than the file list — 1 row
                // per click feels sluggish for reading, matching the usual
                // "a few lines per wheel click" convention.
                const WHEEL_PREVIEW_LINES: usize = 3;
                match (is_preview_side, is_list_side, scroll_up) {
                    (true, _, true) => {
                        for _ in 0..WHEEL_PREVIEW_LINES {
                            app.scroll_preview_up();
                        }
                    }
                    (true, _, false) => {
                        for _ in 0..WHEEL_PREVIEW_LINES {
                            app.scroll_preview_down();
                        }
                    }
                    (false, true, true) => app.pane_mut(side).move_up(),
                    (false, true, false) => app.pane_mut(side).move_down(),
                    (false, false, _) => {}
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

/// The divider between the two sides (see `App::split_handle`): a press on
/// it takes hold of it, a drag moves it, drawn as it goes, and letting go
/// keeps it there for the next start. Returns whether the event was the
/// divider's — then it does nothing else (no row gets picked).
fn drag_split(app: &mut App, mouse: MouseEvent) -> bool {
    let pos = Position::new(mouse.column, mouse.row);
    match (mouse.kind, app.split_drag) {
        (MouseEventKind::Drag(MouseButton::Left), Some(grab)) => {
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
            app.split_drag = Some(mouse.column - app.split_handle.x);
            app.last_click = None;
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
/// its column, and again the other way; the path in the top border goes to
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
        let action = match key {
            pane::SortKey::Name => Action::SortByName,
            pane::SortKey::Extension => Action::SortByExtension,
            pane::SortKey::Size => Action::SortBySize,
            pane::SortKey::Modified => Action::SortByDate,
        };
        return app.run_action(action);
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
    let pane = app.pane_mut(side);
    if right {
        if !pane.in_changes() {
            pane.toggle_mark_at(row);
        }
        app.last_click = None;
        return Ok(());
    }
    pane.select_row(row);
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
            const WHEEL_EDITOR_ROWS: isize = 3;
            let rows = if mouse.kind == MouseEventKind::ScrollUp {
                -WHEEL_EDITOR_ROWS
            } else {
                WHEEL_EDITOR_ROWS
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
        (Dialog::Settings { selected, .. }, DialogHit::Setting { row, side }) => {
            *selected = row;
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
            KeyCode::Char(' ') => app.settings_toggle_selected(),
            KeyCode::Left => app.settings_select_left(),
            KeyCode::Right => app.settings_select_right(),
            KeyCode::Enter => app.settings_save(),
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
            KeyCode::Enter => app.confirm_menu_selection()?,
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
    // the menu on top of it, so those still work as usual — unless Tab gave
    // it to the file list beside it: then everything below is as with no
    // editor open, but Tab, which gives it back.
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
                if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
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
            let page = app.pane_visible_lines;
            app.active_pane().move_page_up(page);
        }
        KeyCode::PageDown => {
            let page = app.pane_visible_lines;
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
        // stays correct if the menu bar is ever relabeled.
        KeyCode::Char(c) if modifiers.contains(KeyModifiers::ALT) => {
            if let Some(idx) = app.menu_category_for(c) {
                app.open_menu_at(idx);
            }
        }
        KeyCode::Char('o') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.request_reveal_terminal();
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
mod tests {

    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn next_image_skips_dirs_and_other_files() {
        let entry = |name: &str, is_dir: bool| pane::Entry {
            name: name.to_string(),
            is_dir,
            size: 0,
            modified: None,
            is_executable: false,
        };
        let entries = [
            entry("..", true),
            entry("a.jpg", false),
            entry("dir.png", true),
            entry("b.txt", false),
            entry("c.PNG", false),
            entry("d.webp", false),
        ];
        assert_eq!(next_image(&entries, 1, true), Some(4));
        assert_eq!(next_image(&entries, 4, true), Some(5));
        assert_eq!(next_image(&entries, 4, false), Some(1));
        assert_eq!(next_image(&entries, 5, true), None);
        assert_eq!(next_image(&entries, 1, false), None);
    }

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn run(left: Option<&str>, right: Option<&str>) -> CliRequest {
        CliRequest::Run {
            left: left.map(OsString::from),
            right: right.map(OsString::from),
        }
    }

    #[test]
    fn no_arguments_starts_the_ui() {
        assert_eq!(parse_args(args(&[])), run(None, None));
    }

    #[test]
    fn version_and_help_flags_are_recognised() {
        for flag in ["-V", "-v", "--version", "-version"] {
            assert_eq!(parse_args(args(&[flag])), CliRequest::Version, "{flag}");
        }
        assert_eq!(parse_args(args(&["-h"])), CliRequest::Help);
        assert_eq!(parse_args(args(&["--help"])), CliRequest::Help);
    }

    #[test]
    fn flags_win_over_directories() {
        assert_eq!(parse_args(args(&["~/a", "-v"])), CliRequest::Version);
        assert_eq!(parse_args(args(&["--nope", "-h"])), CliRequest::Help);
    }

    #[test]
    fn bare_version_is_a_directory() {
        assert_eq!(parse_args(args(&["version"])), run(Some("version"), None));
    }

    #[test]
    fn up_to_two_directories_fill_left_then_right() {
        assert_eq!(parse_args(args(&["."])), run(Some("."), None));
        assert_eq!(parse_args(args(&["a", "b"])), run(Some("a"), Some("b")));
        assert!(matches!(
            parse_args(args(&["a", "b", "c"])),
            CliRequest::Invalid(_)
        ));
    }

    #[test]
    fn unknown_options_are_rejected() {
        assert_eq!(
            parse_args(args(&["-x"])),
            CliRequest::Invalid("unknown option '-x'".into())
        );
        // A lone "-" isn't an option; it's treated as a (nonexistent) dir.
        assert_eq!(parse_args(args(&["-"])), run(Some("-"), None));
    }

    #[test]
    fn resolve_dir_accepts_directories_only() {
        let tmp = std::env::temp_dir().join(format!("pc-resolve-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("file.txt");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(resolve_dir(&tmp), Ok(tmp.canonicalize().unwrap()));
        assert!(
            resolve_dir(&file)
                .unwrap_err()
                .contains("is not a directory")
        );
        assert!(
            resolve_dir(&tmp.join("missing"))
                .unwrap_err()
                .starts_with("cannot open")
        );

        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn version_text_matches_the_package() {
        assert_eq!(
            version_text(),
            format!("peter-commander {}", env!("CARGO_PKG_VERSION"))
        );
    }

    /// An app with the left pane on a fresh directory holding `a.txt`
    /// (`text`), selected — and, with `edit`, open in the editor.
    fn app_on_a_file(name: &str, text: &str, edit: bool) -> (App, PathBuf) {
        let dir = fs_ops::test_dir(&format!("pc_test_main_{name}"));
        std::fs::write(dir.join("a.txt"), text).unwrap();
        let mut app = App::new().unwrap();
        app.left = pane::Pane::new(dir.clone(), false).unwrap();
        app.left.select_name("a.txt");
        app.active = app::Side::Left;
        if edit {
            app.run_action(Action::Edit).unwrap();
            assert!(app.editor.is_some());
        }
        (app, dir)
    }

    fn press(app: &mut App, code: KeyCode) {
        handle_key(app, code, KeyModifiers::NONE).unwrap();
    }

    /// With the quick view's keys: F3 switches hex and text, F5 asks
    /// where to go in hex, Ctrl+F says hex has no find yet; Shift+F4 is
    /// still New File, and F4 edits, as it does without the keys.
    #[test]
    fn f3_and_f5_with_the_quick_view_keys_are_hex_and_goto() {
        let (mut app, dir) = app_on_a_file("hex_keys", "kot\n", false);
        app.builtin_editor = true;
        press(&mut app, KeyCode::F(3));
        app.sync_preview_scroll();
        press(&mut app, KeyCode::Tab);
        assert!(app.quick_view && app.preview_focus);
        assert!(!app.preview_shows_hex());
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view, "F3 inside: hex, not closed");
        assert!(app.preview_shows_hex() && app.editor.is_none());
        ctrl(&mut app, 'f');
        assert!(app.error_dialog.take().unwrap().contains("not yet"));
        assert!(app.quick_search.is_none());
        press(&mut app, KeyCode::F(5));
        assert!(matches!(
            app.dialog,
            Dialog::TextInput {
                kind: app::TextInputKind::Goto,
                ..
            }
        ));
        press(&mut app, KeyCode::Esc);
        handle_key(&mut app, KeyCode::F(4), KeyModifiers::SHIFT).unwrap();
        assert!(matches!(
            app.dialog,
            Dialog::TextInput {
                kind: app::TextInputKind::NewFile,
                ..
            }
        ));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::F(3));
        assert!(!app.preview_shows_hex(), "F3 again: text");
        assert!(app.quick_view);
        // F5 in text is Copy, which the quick view rules out.
        press(&mut app, KeyCode::F(5));
        assert!(matches!(app.dialog, Dialog::None));
        assert!(app.error_dialog.take().unwrap().contains("Copy needs"));
        // A click on the F3 tile does what F3 does.
        let tile = |x| ratatui::layout::Rect::new(x, 23, 7, 1);
        app.fn_key_tiles = vec![(tile(16), Some(Action::View))];
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 17, 23);
        assert!(app.quick_view && app.preview_shows_hex());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// F4 with the quick view's keys edits the file shown, in hex too, as
    /// F4 in the panel does; closing the editor brings the view back.
    #[test]
    fn f4_with_the_quick_view_keys_edits_the_file_shown() {
        for hex in [false, true] {
            let (mut app, dir) = app_on_a_file("preview_f4_edit", "kot\n", false);
            app.builtin_editor = true;
            press(&mut app, KeyCode::F(3));
            app.sync_preview_scroll();
            press(&mut app, KeyCode::Tab);
            if hex {
                press(&mut app, KeyCode::F(3));
                assert!(app.preview_shows_hex());
            }
            press(&mut app, KeyCode::F(4));
            let editor = app.editor.as_ref().expect("F4 edits");
            assert_eq!(editor.path, dir.join("a.txt"));
            assert!(!app.quick_view);
            app.run_action(Action::Close).unwrap();
            assert!(app.editor.is_none());
            assert!(app.quick_view && app.preview_focus, "the view is back");
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // The external editor, set so: asked for, as from the panel.
        let (mut app, dir) = app_on_a_file("preview_f4_external", "kot\n", false);
        app.builtin_editor = false;
        press(&mut app, KeyCode::F(3));
        app.sync_preview_scroll();
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::F(4));
        assert!(app.editor.is_none());
        assert!(matches!(
            app.external_request,
            Some(app::ExternalRequest::Edit(ref path)) if *path == dir.join("a.txt")
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn mkdir_field(app: &App) -> String {
        match &app.dialog {
            Dialog::TextInput { field, .. } => field.text().to_string(),
            _ => panic!("no MkDir dialog"),
        }
    }

    #[test]
    fn file_pack_opens_pack_and_its_keys_pick_the_format() {
        let (mut app, dir) = app_on_a_file("pack_keys", "text", false);
        // Pack is in the File menu only: Alt+F5 is F5, Copy, like the
        // other Alt+F-keys without a meaning of their own.
        assert_eq!(Action::Pack.shortcut(), None);
        handle_key(&mut app, KeyCode::F(5), KeyModifiers::ALT).unwrap();
        assert!(matches!(&app.dialog, Dialog::Transfer(t) if t.kind == app::DialogKind::Copy));
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.dialog, Dialog::None));
        app.open_menu_at(0);
        let items = app.menu_bar()[0].items;
        app.menu_item = items.iter().position(|&a| a == Action::Pack).unwrap();
        press(&mut app, KeyCode::Enter);
        let name = |app: &App| match &app.dialog {
            Dialog::Pack(pack) => pack.field.text().to_string(),
            _ => panic!("no Pack dialog"),
        };
        assert_eq!(name(&app), "a.txt.zip");
        // Typing goes to the name; Down to the formats, where Right picks
        // the next one; Up goes back to the name, where Left moves the
        // cursor.
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(name(&app), "a.txt.zipx");
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        assert_eq!(name(&app), "a.txt.tar.gz");
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Char('Z'));
        assert_eq!(name(&app), "a.txt.tar.gZz");
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.dialog, Dialog::None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_paste_onto_the_command_line_never_runs_it() {
        let (mut app, dir) = app_on_a_file("paste_command", "", false);
        handle_paste(&mut app, "ls\n");
        assert_eq!(app.command_line, "ls");
        assert!(app.error_dialog.is_none(), "one line: nothing to say");
        assert!(app.external_request.is_none());

        app.command_line.clear();
        handle_paste(&mut app, "ls\r\nrm x\n");
        assert_eq!(app.command_line, "ls");
        assert!(app.external_request.is_none());
        assert!(app.error_dialog_is_notice);
        assert!(app.error_dialog.take().unwrap().contains("1 of 2 lines"));

        app.command_line.clear();
        handle_paste(&mut app, "echo\ta\u{1b}b");
        assert_eq!(app.command_line, "echo ab");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_paste_into_a_dialog_field_takes_its_first_line() {
        let (mut app, dir) = app_on_a_file("paste_dialog", "", false);
        app.request_mkdir();
        handle_paste(&mut app, "nowy\nkatalog\n");
        assert_eq!(mkdir_field(&app), "nowy");
        assert!(app.error_dialog.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_paste_into_the_editor_keeps_its_lines_and_a_dialog_without_a_field_ignores_it() {
        let (mut app, dir) = app_on_a_file("paste_editor", "", true);
        handle_paste(&mut app, "one\ntwo\n");
        assert_eq!(app.editor.as_ref().unwrap().lines(), ["one", "two", ""]);
        assert!(app.error_dialog.is_none());

        press(&mut app, KeyCode::Esc);
        assert!(app.dialog_is_unsaved_changes());
        handle_paste(&mut app, "three");
        assert_eq!(app.editor.as_ref().unwrap().lines(), ["one", "two", ""]);
        assert!(app.dialog_is_unsaved_changes());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_unsaved_prompt_takes_the_keys_before_the_editor() {
        let (mut app, dir) = app_on_a_file("unsaved_keys", "x", true);
        press(&mut app, KeyCode::Char('y'));
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog_is_unsaved_changes());
        // Typed with the prompt up, a letter reaches neither it nor the text.
        press(&mut app, KeyCode::Char('z'));
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.dialog, Dialog::None));
        let editor = app.editor.as_ref().expect("Esc cancels: still editing");
        assert_eq!(editor.lines(), ["yx"]);
        assert!(editor.is_modified());

        // Esc, Right to Don't Save, Enter: closed, the file untouched.
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        assert!(app.editor.is_none());
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"x");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn altgr_letters_type_into_dialog_fields_in_every_disguise() {
        let (mut app, dir) = app_on_a_file("altgr_dialog", "", false);
        app.request_mkdir();
        for modifiers in [
            KeyModifiers::NONE,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ] {
            handle_key(&mut app, KeyCode::Char('ó'), modifiers).unwrap();
        }
        // Alt+ASCII and Ctrl+letter stay shortcuts, not text.
        handle_key(&mut app, KeyCode::Char('x'), KeyModifiers::ALT).unwrap();
        handle_key(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL).unwrap();
        assert_eq!(mkdir_field(&app), "óóó");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
        let event = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(app, event).unwrap();
    }

    #[test]
    fn the_mouse_places_the_cursor_in_the_editor_and_drags_select() {
        let (mut app, dir) = app_on_a_file("editor_mouse", "hello\nworld\n", true);
        // As drawn: the text from (41, 2), 30 by 10 cells.
        app.editor_area = ratatui::layout::Rect::new(40, 1, 32, 14);
        app.editor_text_area = ratatui::layout::Rect::new(41, 2, 30, 10);
        app.menu_bar_tiles = vec![(ratatui::layout::Rect::new(1, 0, 6, 1), 1)];
        let down = MouseEventKind::Down(MouseButton::Left);
        let drag = MouseEventKind::Drag(MouseButton::Left);
        let cursor = |app: &App| app.editor.as_ref().unwrap().cursor();

        mouse(&mut app, down, 43, 3);
        assert_eq!(cursor(&app), editor::Pos::new(1, 2));
        // Dragged past the text area's left and top edges: held to them.
        mouse(&mut app, drag, 5, 0);
        assert_eq!(cursor(&app), editor::Pos::new(0, 0));
        assert_eq!(
            app.editor.as_ref().unwrap().selected_text().as_deref(),
            Some("hello\nwo")
        );
        // Far right and below: the end of the text.
        mouse(&mut app, drag, 79, 23);
        assert_eq!(cursor(&app), editor::Pos::new(1, 5));
        // Outside the text, a press only counts on the menu bar.
        mouse(&mut app, down, 79, 23);
        assert_eq!(cursor(&app), editor::Pos::new(1, 5));
        mouse(&mut app, down, 2, 0);
        assert!(app.menu_open);
        assert_eq!(app.menu_category, 1);
        app.close_menu();

        // With the find bar open, clicks leave the found text selected.
        mouse(&mut app, down, 41, 2);
        handle_key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL).unwrap();
        for c in "wor".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let found = app.editor.as_ref().unwrap().selection();
        mouse(&mut app, down, 45, 2);
        mouse(&mut app, drag, 46, 3);
        assert_eq!(app.editor.as_ref().unwrap().selection(), found);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn left_and_right_scroll_an_unwrapped_preview_with_the_focus_on_it() {
        let (mut app, dir) = app_on_a_file("preview_keys", &"x".repeat(100), false);
        app.run_action(Action::View).unwrap();
        app.preview_visible_width = 38;
        app.wrap_lines = false;
        press(&mut app, KeyCode::Right);
        assert_eq!(app.preview_scroll_x, 0, "the listing has the focus");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.preview_scroll_x, 8);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.preview_scroll_x, 4);
        // Home stays "to the top", as before.
        press(&mut app, KeyCode::Home);
        assert_eq!((app.preview_scroll, app.preview_scroll_x), (0, 4));
        app.wrap_lines = true;
        press(&mut app, KeyCode::Right);
        assert_eq!(
            app.preview_scroll_x, 4,
            "wrapped text doesn't scroll sideways"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// On a screen too short for the menu and F-key bars, clicks go by
    /// what's drawn: nothing on the top or bottom row, until the menu is
    /// opened over the panes, and then its bar and items take clicks.
    #[test]
    fn clicks_on_a_screen_without_the_bars() {
        let (mut app, dir) = app_on_a_file("short_clicks", "x\n", false);
        let draw_at = |app: &mut App, height| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, height)).unwrap();
            terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        };
        let draw = |app: &mut App| draw_at(app, 10);
        let down = MouseEventKind::Down(MouseButton::Left);
        // Taller first, so there were bars to click before the screen shrank.
        draw_at(&mut app, 12);
        let quit = |app: &App, row| {
            app.fn_key_tiles.iter().any(|(rect, action)| {
                rect.contains(Position::new(76, row)) && *action == Some(Action::Quit)
            })
        };
        assert!(quit(&app, 11));
        draw(&mut app);
        assert!(app.fn_key_tiles.is_empty());
        // Row 0 is the panes' top border (its corner: no path there to
        // copy), the last row the command line.
        mouse(&mut app, down, 0, 0);
        assert!(!app.menu_open);
        mouse(&mut app, down, 76, 9);
        assert!(!app.menu_open && matches!(app.dialog, Dialog::None));
        assert!(!app.should_quit);

        app.open_menu();
        draw(&mut app);
        // "Options" on the bar drawn over the top row.
        let (options, _) = app.menu_bar_tiles[1];
        mouse(&mut app, down, options.x + 1, 0);
        assert!(app.menu_open);
        assert_eq!(app.menu_category, 1);
        draw(&mut app);
        let (settings, _) = app.menu_item_tiles[0];
        mouse(&mut app, down, settings.x + 1, settings.y);
        assert!(!app.menu_open);
        assert!(app.dialog_is_settings());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A menu cut short by the screen takes clicks on the items it shows,
    /// scrolled: the bottom row is the last item once the menu has
    /// scrolled down to it.
    #[test]
    fn clicks_on_a_scrolled_menu_go_to_the_items_shown() {
        let (mut app, dir) = app_on_a_file("scrolled_menu_clicks", "x\n", false);
        let draw = |app: &mut App| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 10)).unwrap();
            terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        };
        let down = MouseEventKind::Down(MouseButton::Left);
        // Command, from About up: Up wraps to Quit at the bottom.
        app.open_menu_at(2);
        app.menu_up();
        draw(&mut app);
        let items = app.menu_bar()[2].items;
        assert_eq!(app.menu_item_tiles.len(), 7);
        let (bottom, idx) = *app.menu_item_tiles.last().unwrap();
        assert_eq!((bottom.y, items[idx]), (8, Action::Quit));
        // The top row shows what's scrolled there, not the menu's first item.
        let (top, idx) = app.menu_item_tiles[0];
        assert_eq!(top.y, 2);
        assert_eq!(idx, app.menu_view[app.menu_view.len() - 7]);
        assert_ne!(items[idx], items[0]);
        mouse(&mut app, down, bottom.x + 1, bottom.y);
        assert!(!app.menu_open);
        assert!(matches!(app.dialog, Dialog::ConfirmQuit));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The wheel over a menu taller than the screen moves its view a row
    /// a notch, as far as it goes; the selection comes along to stay in
    /// sight, drawing leaves the view where the wheel put it, and clicks go
    /// to the items then shown.
    #[test]
    fn the_wheel_scrolls_a_menu_taller_than_the_screen() {
        let (mut app, dir) = app_on_a_file("wheel_menu", "x\n", false);
        let draw_at = |app: &mut App, height| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, height)).unwrap();
            terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        };
        let draw = |app: &mut App| draw_at(app, 10);
        // Notches closer together than that are taken for one.
        let wheel = |app: &mut App, kind| {
            std::thread::sleep(std::time::Duration::from_millis(25));
            mouse(app, kind, 40, 5);
        };
        let tile_ids =
            |app: &App| -> Vec<usize> { app.menu_item_tiles.iter().map(|&(_, idx)| idx).collect() };

        // A menu that fits doesn't move.
        app.open_menu_at(2);
        draw_at(&mut app, 24);
        let all = tile_ids(&app);
        wheel(&mut app, MouseEventKind::ScrollDown);
        draw_at(&mut app, 24);
        assert_eq!(tile_ids(&app), all);
        assert_eq!(app.menu_item, all[0]);

        // Command, 7 rows on 10: down a notch, the selection off the top
        // goes to the new top row.
        app.open_menu_at(2);
        draw(&mut app);
        let view = app.menu_view.clone();
        assert!(view.len() > 7);
        assert_eq!(tile_ids(&app), view[..7]);
        wheel(&mut app, MouseEventKind::ScrollDown);
        draw(&mut app);
        assert_eq!(tile_ids(&app), view[1..8]);
        assert_eq!(app.menu_item, view[1]);
        // A click on a row other than the selection runs what it shows.
        let items = app.menu_bar()[2].items;
        let (row, idx) = app.menu_item_tiles[3];
        assert_eq!(idx, view[4]);
        assert_ne!(idx, app.menu_item);
        assert!(matches!(
            items[idx],
            Action::SortByName | Action::SortByExtension | Action::SortBySize
        ));
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            row.x + 1,
            row.y,
        );
        assert!(!app.menu_open);
        assert_eq!(app.menu_item, idx);
        app.open_menu_at(2);
        draw(&mut app);
        wheel(&mut app, MouseEventKind::ScrollDown);
        draw(&mut app);
        assert_eq!(tile_ids(&app), view[1..8]);
        // Down to the end, and no further.
        for _ in 0..view.len() {
            wheel(&mut app, MouseEventKind::ScrollDown);
        }
        draw(&mut app);
        let end = view.len() - 7;
        assert_eq!(tile_ids(&app), view[end..]);
        // Up a notch: the selection, still in sight, stays.
        let selected = app.menu_item;
        wheel(&mut app, MouseEventKind::ScrollUp);
        draw(&mut app);
        assert_eq!(app.menu_item, selected);
        assert_eq!(tile_ids(&app), view[end - 1..view.len() - 1]);
        // The keyboard takes it from there.
        app.menu_up();
        draw(&mut app);
        assert!(tile_ids(&app).contains(&app.menu_item));

        // Down again to Quit at the bottom, and a click on it.
        wheel(&mut app, MouseEventKind::ScrollDown);
        wheel(&mut app, MouseEventKind::ScrollDown);
        draw(&mut app);
        let items = app.menu_bar()[2].items;
        let (bottom, idx) = *app.menu_item_tiles.last().unwrap();
        assert_eq!((bottom.y, items[idx]), (8, Action::Quit));
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            bottom.x + 1,
            bottom.y,
        );
        assert!(!app.menu_open);
        assert!(matches!(app.dialog, Dialog::ConfirmQuit));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clicking_the_f_key_bar_while_editing_does_what_the_editor_does() {
        let (mut app, dir) = app_on_a_file("editor_fn_clicks", "x\n", true);
        app.editor_text_area = ratatui::layout::Rect::new(41, 2, 30, 10);
        let tile = |x| ratatui::layout::Rect::new(x, 23, 7, 1);
        app.fn_key_tiles = vec![
            (tile(32), Some(Action::Copy)),
            (tile(24), Some(Action::Edit)),
        ];
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, down, 33, 23);
        assert!(app.job.is_none() && matches!(app.dialog, Dialog::None));
        assert!(!app.editor.as_ref().unwrap().full_screen);
        mouse(&mut app, down, 25, 23);
        assert!(app.editor.as_ref().unwrap().full_screen);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The quick view of `a.txt` (holding `text`) open, the keyboard on it.
    fn previewing(name: &str, text: &str) -> (App, PathBuf) {
        let (mut app, dir) = app_on_a_file(name, text, false);
        std::fs::write(dir.join("b.txt"), "kot b\n").unwrap();
        app.left.reload().unwrap();
        app.left.select_name("a.txt");
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view);
        app.sync_preview_scroll();
        app.preview_visible_lines = 10;
        app.preview_visible_width = 38;
        press(&mut app, KeyCode::Tab);
        assert!(app.preview_focus);
        (app, dir)
    }

    /// Ctrl+S is only the editor's Save: in the panels it does nothing, and
    /// Settings, reached through F9 > Options, shows no key in the menu.
    #[test]
    fn ctrl_s_in_the_panels_does_nothing() {
        let (mut app, dir) = app_on_a_file("ctrl_s_panels", "x\n", false);
        ctrl(&mut app, 's');
        assert!(matches!(app.dialog, Dialog::None));
        assert!(!app.menu_open && app.editor.is_none());
        assert_eq!(app.command_line, "", "not typed either");
        assert_eq!(app.menu_shortcut(Action::Settings), None);
        assert_eq!(Action::Settings.shortcut(), None);
        std::fs::remove_dir_all(&dir).unwrap();
        // Nor with the quick view's keyboard.
        let (mut app, dir) = previewing("ctrl_s_preview", "x\n");
        ctrl(&mut app, 's');
        assert!(matches!(app.dialog, Dialog::None));
        assert!(app.quick_view && app.editor.is_none());
        assert_eq!(app.command_line, "");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn ctrl(app: &mut App, c: char) {
        handle_key(app, KeyCode::Char(c), KeyModifiers::CONTROL).unwrap();
    }

    fn preview_selection(app: &App) -> Option<(editor::Pos, editor::Pos)> {
        app.preview_find
            .as_ref()
            .and_then(|find| find.text.selection())
    }

    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    #[test]
    fn ctrl_g_toggles_the_changes_view_and_enter_and_esc_leave_it() {
        let base = std::env::temp_dir().join("pc_test_ctrl_g");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src")).unwrap();
        std::fs::write(base.join("src/a.rs"), "x").unwrap();
        let mut app = App::new().unwrap();
        app.left = pane::Pane::new(base.clone(), false).unwrap();
        app.active = app::Side::Left;
        let mut status =
            git::parse_status(b"1 .M N... 1 1 1 a a src/a.rs\0? x\0? y\0# branch.head main\0");
        status.root = base.clone();
        app.left.git.set_view(&base, status, "");
        ctrl(&mut app, 'g');
        assert!(app.left.in_changes());
        press(&mut app, KeyCode::Esc);
        assert!(!app.left.in_changes());
        ctrl(&mut app, 'g');
        ctrl(&mut app, 'g');
        assert!(!app.left.in_changes());
        // Typed text and Enter: the command line comes first.
        ctrl(&mut app, 'g');
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter);
        assert!(fs_ops::is_same_path(app.left.real_dir(), &base.join("src")));
        assert_eq!(app.left.selected_entry().unwrap().name, "a.rs");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn enter_goes_into_an_unpushed_commit_and_out_and_f3_still_closes_on_one() {
        use git::test_repo::*;
        if !has_git() {
            return;
        }
        let name = "pc_test_keys_unpushed";
        let work = with_origin(name, &[("a.txt", "a\n")]);
        push(&work);
        std::fs::write(work.join("b.txt"), "b\n").unwrap();
        let hash = commit_all(&work, "Add b");
        std::fs::write(work.join("a.txt"), "dirty\n").unwrap();
        let mut app = App::new().unwrap();
        app.left = pane::Pane::new(work.clone(), false).unwrap();
        app.active = app::Side::Left;
        let fresh = git::query(&work).unwrap();
        app.left
            .git
            .set_view(&work, (*fresh.status).clone(), &fresh.prefix);
        ctrl(&mut app, 'g');
        let changes = |app: &App| app.left.changes.as_ref().unwrap().selected;
        assert_eq!(changes(&app), 0);
        // F3 on the changed file, then down onto the commit: F3 closes.
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view);
        press(&mut app, KeyCode::Down);
        assert_eq!(changes(&app), 1);
        press(&mut app, KeyCode::F(3));
        assert!(!app.quick_view);
        // Enter: into the commit; Enter on `..`: back, on it.
        press(&mut app, KeyCode::Enter);
        assert!(app.left.changes.as_ref().unwrap().commit.is_some());
        press(&mut app, KeyCode::Enter);
        let view = app.left.changes.as_ref().unwrap();
        assert!(view.commit.is_none());
        assert_eq!(view.selected_commit().unwrap().hash, hash);
        remove(name);
    }

    #[test]
    fn ctrl_d_switches_the_diff_shown_either_side_having_the_keys() {
        let (mut app, dir) = app_on_a_file("ctrl_d_diff", "x\n", false);
        std::fs::write(dir.join("new.txt"), "one\n").unwrap();
        let mut status = git::parse_status(b"# branch.oid abc\0? new.txt\0");
        status.root = dir.clone();
        app.left.git.set_view(&dir, status, "");
        app.run_action(Action::GitChanges).unwrap();
        app.quick_view = true;
        let changes = app.left.changes.as_mut().unwrap();
        changes.selected = changes
            .rows
            .iter()
            .position(|row| row.path == "new.txt")
            .unwrap();
        assert!(app.left.readable_diff, "readable by default");
        ctrl(&mut app, 'd');
        assert!(!app.left.readable_diff && !app.right.readable_diff);
        assert!(app.command_line.is_empty(), "nothing typed");
        app.preview_focus = true;
        ctrl(&mut app, 'd');
        assert!(app.left.readable_diff);
        ctrl(&mut app, 'd');
        assert!(!app.left.readable_diff);
        assert!(app.readable_diffs, "the setting stays");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ctrl_g_on_the_preview_goes_to_a_line_and_on_the_listing_is_git_changes() {
        let text: String = (1..=40).map(|n| format!("{n}\n")).collect();
        let (mut app, dir) = previewing("preview_goto_line", &text);
        let asks_line = |app: &App| {
            matches!(
                app.dialog,
                Dialog::TextInput {
                    kind: app::TextInputKind::GotoLine,
                    ..
                }
            )
        };
        ctrl(&mut app, 'g');
        assert!(asks_line(&app));
        for c in "15".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.dialog, Dialog::None));
        // Off screen: line 15 (row 14) in the middle of the view.
        assert!(app.preview_visible_lines < 15);
        assert_eq!(app.preview_scroll, 14 - app.preview_visible_lines / 2);
        // The listing's keys: Ctrl+G is Git Changes, not Go to line.
        press(&mut app, KeyCode::Tab);
        ctrl(&mut app, 'g');
        assert!(!asks_line(&app));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ctrl_f_on_the_preview_finds_in_it_and_on_the_listing_searches_names() {
        let (mut app, dir) = previewing("preview_find_keys", "kot pies\nKOT\nkot\n");
        ctrl(&mut app, 'f');
        assert!(app.preview_find_bar_open());
        assert!(app.quick_search.is_none());
        typed(&mut app, "kot");
        assert_eq!(app.command_line, "", "typing goes to the bar");
        let status = |app: &App| {
            app.preview_find
                .as_ref()
                .unwrap()
                .text
                .find
                .as_ref()
                .unwrap()
                .status()
        };
        assert_eq!(status(&app), "1/3");
        press(&mut app, KeyCode::F(3));
        assert_eq!(status(&app), "2/3");
        handle_key(&mut app, KeyCode::F(3), KeyModifiers::SHIFT).unwrap();
        handle_key(&mut app, KeyCode::F(3), KeyModifiers::SHIFT).unwrap();
        assert_eq!(status(&app), "3/3", "wraps backwards");
        // Enter keeps the match; F3 goes on with the bar closed.
        press(&mut app, KeyCode::Enter);
        assert!(!app.preview_find_bar_open());
        assert_eq!(preview_selection(&app).unwrap().0, editor::Pos::new(2, 0));
        press(&mut app, KeyCode::F(3));
        assert_eq!(preview_selection(&app).unwrap().0, editor::Pos::new(0, 0));
        assert!(app.quick_view, "F3 is Next here, not closing the view");
        // Esc in steps: the match first, then as before (the command line).
        app.command_line = "ls".to_string();
        press(&mut app, KeyCode::Esc);
        assert_eq!(preview_selection(&app), None);
        assert_eq!(app.command_line, "ls");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.command_line, "");
        // On the listing Ctrl+F is the quick search, and F3 closes the view.
        press(&mut app, KeyCode::Tab);
        ctrl(&mut app, 'f');
        assert!(app.quick_search.is_some());
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::F(3));
        assert!(!app.quick_view);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn esc_in_the_preview_find_bar_clears_everything() {
        let (mut app, dir) = previewing("preview_find_esc", "kot\n");
        ctrl(&mut app, 'f');
        typed(&mut app, "kot");
        assert!(preview_selection(&app).is_some());
        press(&mut app, KeyCode::Esc);
        assert!(!app.preview_find_bar_open());
        assert_eq!(preview_selection(&app), None);
        // Up/Down don't belong to the bar: they scroll the preview.
        ctrl(&mut app, 'f');
        press(&mut app, KeyCode::Down);
        assert!(app.preview_find_bar_open());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// F3 inside the quick view is another view (hex), not closing it:
    /// Esc closes it, as does F3 from the panel (Tab).
    #[test]
    fn f3_on_the_preview_with_nothing_searched_is_hex_and_esc_closes_it() {
        let (mut app, dir) = previewing("preview_find_f3", "kot\n");
        assert!(!app.preview_next_mode());
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view && app.preview_shows_hex());
        press(&mut app, KeyCode::Esc);
        assert!(!app.quick_view && !app.preview_focus);
        // From the panel, F3 opens and closes it as before.
        press(&mut app, KeyCode::F(3));
        assert!(
            app.quick_view && !app.preview_shows_hex(),
            "as it comes again"
        );
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        assert!(!app.preview_focus);
        press(&mut app, KeyCode::F(3));
        assert!(!app.quick_view);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// F3 is Find Next while the match is on screen; once Esc lets go of
    /// it (or on another file), F3 is Hex again, and Shift+F3 still
    /// knows the query.
    #[test]
    fn another_previewed_file_drops_the_find_but_shift_f3_still_knows_the_query() {
        let (mut app, dir) = previewing("preview_find_other", "kot\nkot\n");
        ctrl(&mut app, 'f');
        typed(&mut app, "kot");
        press(&mut app, KeyCode::Enter);
        assert!(app.preview_f3_finds_next());
        press(&mut app, KeyCode::F(3));
        assert_eq!(
            preview_selection(&app),
            Some((editor::Pos::new(1, 0), editor::Pos::new(1, 3))),
            "F3: the next match"
        );
        assert!(!app.preview_shows_hex());
        press(&mut app, KeyCode::Esc);
        assert!(app.quick_view && preview_selection(&app).is_none());
        assert!(!app.preview_f3_finds_next());
        press(&mut app, KeyCode::F(3));
        assert!(app.preview_shows_hex(), "no match shown: F3 is Hex");
        press(&mut app, KeyCode::F(3));
        assert!(!app.preview_shows_hex());

        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Down);
        app.sync_preview_scroll();
        assert!(app.preview_find.is_none());
        press(&mut app, KeyCode::Tab);
        assert!(app.preview_next_mode() && !app.preview_f3_finds_next());
        handle_key(&mut app, KeyCode::F(3), KeyModifiers::SHIFT).unwrap();
        let find = app.preview_find.as_ref().unwrap();
        assert_eq!(find.target, dir.join("b.txt"));
        assert_eq!(
            find.text.selection(),
            Some((editor::Pos::new(0, 0), editor::Pos::new(0, 3)))
        );
        assert!(app.preview_f3_finds_next(), "and F3 goes on from there");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A diff in the quick view has no hex: F3 inside does nothing (its
    /// tile dimmed), F4 edits the work-tree file.
    #[test]
    fn f3_and_f4_on_a_diff_in_the_quick_view() {
        let (mut app, dir) = app_on_a_file("preview_diff_keys", "x\n", false);
        app.builtin_editor = true;
        std::fs::write(dir.join("new.txt"), "one\n").unwrap();
        let mut status = git::parse_status(b"# branch.oid abc\0? new.txt\0");
        status.root = dir.clone();
        app.left.git.set_view(&dir, status, "");
        app.run_action(Action::GitChanges).unwrap();
        let changes = app.left.changes.as_mut().unwrap();
        changes.selected = changes
            .rows
            .iter()
            .position(|row| row.path == "new.txt")
            .unwrap();
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view);
        press(&mut app, KeyCode::Tab);
        assert!(app.preview_focus && !app.preview_can_hex());
        let f3 = menu::FN_KEYS.iter().find(|k| k.key == "F3").unwrap();
        assert_eq!(app.preview_fn_key(f3), Some(("Hex", false)));
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view && app.preview_focus, "F3 does nothing here");
        assert!(!app.preview_shows_hex());
        press(&mut app, KeyCode::F(4));
        let editor = app.editor.as_ref().expect("F4 edits the file");
        assert!(fs_ops::is_same_path(&editor.path, &dir.join("new.txt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_preview_scrolls_to_the_match_down_and_sideways() {
        let mut text = "x\n".repeat(80);
        text.push_str(&format!("{}kot\n", " ".repeat(200)));
        for wrap in [false, true] {
            let (mut app, dir) = previewing("preview_find_scroll", &text);
            app.wrap_lines = wrap;
            ctrl(&mut app, 'f');
            typed(&mut app, "kot");
            if wrap {
                // Line 80 starts at row 80; its match is some rows on.
                assert!(app.preview_scroll > 80 - 9, "{}", app.preview_scroll);
                assert_eq!(app.preview_scroll_x, 0);
            } else {
                // Nine rows show above the bar; the match's on the last.
                assert_eq!(app.preview_scroll, 80 - 8);
                assert!(app.preview_scroll_x > 200 - 38 && app.preview_scroll_x <= 200);
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn ctrl_f_on_a_preview_that_is_not_text_is_the_quick_search() {
        let (mut app, dir) = app_on_a_file("preview_find_dir", "", false);
        std::fs::create_dir(dir.join("sub")).unwrap();
        app.left.reload().unwrap();
        app.left.select_name("sub");
        press(&mut app, KeyCode::F(3));
        press(&mut app, KeyCode::Tab);
        ctrl(&mut app, 'f');
        assert!(app.preview_find.is_none());
        assert!(app.quick_search.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An editor open on `a.txt` (changed, not saved) beside a list of
    /// `a.txt`, `b.txt` and `sub/`, the list's cursor on `a.txt`.
    fn editing_beside_a_list(name: &str) -> (App, PathBuf) {
        let (mut app, dir) = app_on_a_file(name, "jeden\ndwa\n", true);
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        app.left.reload().unwrap();
        app.left.select_name("a.txt");
        press(&mut app, KeyCode::Char('x'));
        assert!(app.editor.as_ref().unwrap().is_modified());
        (app, dir)
    }

    /// Every kind of key, with the modifiers that make a difference.
    fn all_keys() -> Vec<(KeyCode, KeyModifiers)> {
        let none = KeyModifiers::NONE;
        let shift = KeyModifiers::SHIFT;
        let alt = KeyModifiers::ALT;
        let ctrl = KeyModifiers::CONTROL;
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        let mut keys = Vec::new();
        for n in 1..=10 {
            for m in [none, shift, alt] {
                keys.push((KeyCode::F(n), m));
            }
        }
        for c in ['a', 'Z', '1', ' ', '/', 'ą', 'ó', 'ł', 'Ż'] {
            for m in [none, shift, alt, altgr] {
                keys.push((KeyCode::Char(c), m));
            }
        }
        for c in 'a'..='z' {
            keys.push((KeyCode::Char(c), ctrl));
        }
        for code in [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Insert,
            KeyCode::Delete,
            KeyCode::Backspace,
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::BackTab,
        ] {
            for m in [none, shift, ctrl] {
                keys.push((code, m));
            }
        }
        for code in [KeyCode::Tab, KeyCode::BackTab, KeyCode::Enter] {
            keys.push((code, alt));
        }
        keys
    }

    /// Whatever a key opened, closed again — without answering anything.
    fn settle(app: &mut App) {
        app.cancel_dialog();
        app.error_dialog = None;
        app.close_menu();
        app.help_open = false;
        app.logs_open = false;
        app.about_open = false;
        app.end_quick_search();
        app.external_request = None;
    }

    fn panes_snapshot(app: &App) -> String {
        format!(
            "{:?}",
            [&app.left, &app.right].map(|pane| (
                pane.shown_path(),
                pane.selected,
                {
                    let mut marked: Vec<_> = pane.marked.iter().cloned().collect();
                    marked.sort();
                    marked
                },
                pane.sort_key,
                pane.sort_reversed,
                pane.hide_hidden,
            ))
        ) + &format!("{:?}{}", app.active, app.command_line)
    }

    /// `editing_beside_a_list`, with all a leaked key could show itself on:
    /// something in the clipboard to paste, an indented line to unindent,
    /// and a selection to copy, cut or type over.
    fn matrix_fixture(name: &str) -> (App, PathBuf) {
        let (mut app, dir) = editing_beside_a_list(name);
        app.clipboard.copy("ZZZ".to_string());
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Home);
        typed(&mut app, "    ");
        handle_key(&mut app, KeyCode::Right, KeyModifiers::SHIFT).unwrap();
        assert!(app.editor.as_ref().unwrap().selection().is_some());
        (app, dir)
    }

    /// What a key left open, by kind, before `settle` closes it.
    fn opened(app: &App) -> String {
        let dialog = match &app.dialog {
            Dialog::None => "none".to_string(),
            Dialog::UnsavedChanges { .. } => "unsaved".to_string(),
            Dialog::Rename { src, .. } => format!("rename {}", src.display()),
            Dialog::TextInput { kind, .. } => format!("text {kind:?}"),
            Dialog::Settings { .. } => "settings".to_string(),
            Dialog::ConfirmQuit => "quit".to_string(),
            _ => "other dialog".to_string(),
        };
        format!(
            "{dialog}; external {}; menu {}; help {}",
            app.external_request.is_some(),
            if !app.menu_open {
                "closed"
            } else if app
                .menu_bar()
                .iter()
                .any(|category| category.title == "Edit")
            {
                "editor's"
            } else {
                "the panes'"
            },
            if app.help_open {
                app.help_page.to_string()
            } else {
                "closed".to_string()
            },
        )
    }

    #[test]
    fn with_the_list_focused_no_key_reaches_the_editor() {
        for (code, modifiers) in all_keys() {
            let (mut app, dir) = matrix_fixture("route_list");
            press(&mut app, KeyCode::Tab);
            assert!(app.list_focus);
            let before = app.editor.as_ref().unwrap().snapshot();
            let clipboard = app.clipboard.paste();
            handle_key(&mut app, code, modifiers).unwrap();
            settle(&mut app);
            let editor = app.editor.as_ref().expect("the editor stays open");
            assert_eq!(editor.snapshot(), before, "{code:?} {modifiers:?}");
            assert_eq!(app.clipboard.paste(), clipboard, "{code:?} {modifiers:?}");
            // Only Tab, and F4 or Enter (which edits a text file as F4
            // does) on the edited file, give the keyboard back.
            // (Esc, F3, F10 and Ctrl+Q ask about the editor's changes —
            // answered with Cancel here — and the editor stays as it was.)
            let back = code == KeyCode::Tab
                || code == KeyCode::F(4) && !modifiers.contains(KeyModifiers::SHIFT)
                || code == KeyCode::Enter;
            assert_eq!(app.list_focus, !back, "{code:?} {modifiers:?}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // A paste too.
        let (mut app, dir) = matrix_fixture("route_list_paste");
        press(&mut app, KeyCode::Tab);
        let before = app.editor.as_ref().unwrap().snapshot();
        handle_paste(&mut app, "ls -l");
        assert_eq!(app.editor.as_ref().unwrap().snapshot(), before);
        assert_eq!(app.command_line, "ls -l");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn with_the_editor_focused_no_key_reaches_the_list() {
        let edited = |dir: &Path| format!("rename {}", dir.join("a.txt").display());
        for (code, modifiers) in all_keys() {
            let (mut app, dir) = matrix_fixture("route_editor");
            let before = panes_snapshot(&app);
            handle_key(&mut app, code, modifiers).unwrap();
            // What the editor may open: its own prompt, the Rename of its
            // file, Save As, Go to line, its help page and its menu bar —
            // never a pane dialog, nothing run, the panes' menus or help.
            let what = opened(&app);
            let (dialog, rest) = what.split_once(';').unwrap();
            assert!(
                ["none", "unsaved", "text SaveAs", "text GotoLine"].contains(&dialog)
                    || dialog == edited(&dir),
                "{code:?} {modifiers:?} opened {what}"
            );
            assert!(
                rest.contains("external false"),
                "{code:?} {modifiers:?}: {what}"
            );
            assert!(
                !rest.contains("the panes'"),
                "{code:?} {modifiers:?}: {what}"
            );
            assert!(
                rest.ends_with("help closed")
                    || rest.ends_with(&format!("help {}", app::EDITOR_HELP_PAGE)),
                "{code:?} {modifiers:?}: {what}"
            );
            settle(&mut app);
            assert_eq!(panes_snapshot(&app), before, "{code:?} {modifiers:?}");
            assert!(app.quick_search.is_none() && !app.quick_view);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        let (mut app, dir) = editing_beside_a_list("route_editor_paste");
        let before = panes_snapshot(&app);
        handle_paste(&mut app, "ls -l");
        assert_eq!(panes_snapshot(&app), before);
        assert_eq!(app.editor.as_ref().unwrap().lines()[0], "xls -ljeden");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_list_beside_the_editor_works_as_with_no_editor() {
        let (mut app, dir) = editing_beside_a_list("list_keys");
        press(&mut app, KeyCode::Tab);
        // Moving and marking, the command line, Esc clearing it — and never
        // closing the editor.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.left.entries[app.left.selected].name, "b.txt");
        press(&mut app, KeyCode::Insert);
        assert!(app.left.marked.contains("b.txt"));
        typed(&mut app, "ls");
        assert_eq!(app.command_line, "ls");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.command_line, "");
        assert!(app.editor.is_some(), "the command line goes first");
        // Then Esc closes the editor, as from the editor: asking first.
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog_is_unsaved_changes());
        press(&mut app, KeyCode::Esc);
        assert!(app.editor.is_some());
        // The usual menu bar and its items, F2 renaming the list's entry.
        assert_eq!(app.menu_bar()[0].items, menu::MENU_BAR[0].items);
        assert!(app.action_enabled(Action::MkDir) && app.action_enabled(Action::Delete));
        // Copy and Move would go to the other pane, under the editor.
        for (key, verb) in [(5, "Copy"), (6, "Move")] {
            assert!(!app.action_enabled(if key == 5 { Action::Copy } else { Action::Move }));
            press(&mut app, KeyCode::F(key));
            assert!(matches!(app.dialog, Dialog::None));
            assert!(app.error_dialog.take().unwrap().starts_with(verb));
        }
        press(&mut app, KeyCode::F(2));
        match &app.dialog {
            Dialog::Rename { src, .. } => assert_eq!(src, &dir.join("b.txt")),
            _ => panic!("no Rename dialog"),
        }
        app.cancel_dialog();
        // Ctrl+S is the editor's Save only: on the list it does nothing.
        ctrl(&mut app, 's');
        assert!(matches!(app.dialog, Dialog::None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn esc_on_the_list_closes_an_unchanged_editor_back_to_the_view_before() {
        let (mut app, dir) = app_on_a_file("list_esc_closes", "x\n", false);
        press(&mut app, KeyCode::F(3));
        press(&mut app, KeyCode::F(4));
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Esc);
        assert!(app.editor.is_none());
        assert!(app.quick_view, "back to the quick view F4 replaced");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn f3_beside_the_editor_closes_it_for_the_quick_view_asking_first() {
        let (mut app, dir) = editing_beside_a_list("list_f3");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Down);
        // Unsaved changes: asked first; Cancel leaves everything as it was.
        press(&mut app, KeyCode::F(3));
        assert!(app.dialog_is_unsaved_changes());
        press(&mut app, KeyCode::Esc);
        assert!(app.editor.is_some() && !app.quick_view && app.list_focus);
        // Don't Save: the quick view of the file under the cursor.
        press(&mut app, KeyCode::F(3));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        assert!(app.editor.is_none());
        assert!(app.quick_view && !app.preview_focus);
        assert_eq!(app.left.preview_target(), Some(dir.join("b.txt")));
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"jeden\ndwa\n");
        // Unchanged, no question.
        press(&mut app, KeyCode::Esc);
        assert!(!app.quick_view, "Esc closes the quick view");
        press(&mut app, KeyCode::F(4));
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::F(3));
        assert!(app.editor.is_none() && app.quick_view);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn f4_beside_the_editor_goes_back_to_it_or_opens_another_file() {
        let (mut app, dir) = editing_beside_a_list("list_f4");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::F(4));
        assert!(!app.list_focus, "on the edited file: back to it");
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));

        // Another file, with unsaved changes: asked first; Cancel keeps all.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(4));
        assert!(app.dialog_is_unsaved_changes());
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
        assert!(app.editor.as_ref().unwrap().is_modified());
        // Don't Save: the other file, with the keyboard.
        press(&mut app, KeyCode::F(4));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.path, dir.join("b.txt"));
        assert!(!editor.is_modified() && !app.list_focus);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"jeden\ndwa\n");
        // Unchanged, the next one opens straight away; a directory doesn't.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::F(4));
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
        press(&mut app, KeyCode::Tab);
        app.left.select_name("sub");
        press(&mut app, KeyCode::F(4));
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
        assert!(app.list_focus);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quitting_from_the_list_still_asks_about_the_editors_changes() {
        for (code, modifiers) in [
            (KeyCode::F(10), KeyModifiers::NONE),
            (KeyCode::Char('q'), KeyModifiers::CONTROL),
        ] {
            let (mut app, dir) = editing_beside_a_list("list_quit");
            press(&mut app, KeyCode::Tab);
            handle_key(&mut app, code, modifiers).unwrap();
            assert!(matches!(
                app.dialog,
                Dialog::UnsavedChanges {
                    quit_after: true,
                    ..
                }
            ));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn f10_and_ctrl_q_quit_while_an_archive_is_being_read() {
        for (code, modifiers) in [
            (KeyCode::F(10), KeyModifiers::NONE),
            (KeyCode::Char('q'), KeyModifiers::CONTROL),
        ] {
            let (mut app, dir) = app_on_a_file("archive_read_quit", "", false);
            archive::tests::zip_with(&dir.join("pack.zip"), &[("a.txt", b"a")]);
            app.left.reload().unwrap();
            app.left.select_name("pack.zip");
            // An index that never comes until it's given up on.
            app.set_indexer(Arc::new(|_: &Path, cancel: &AtomicBool| {
                while !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(fs_ops::Cancelled.into())
            }));
            press(&mut app, KeyCode::Enter);
            assert!(app.archive_load.is_some());
            // Other keys still do nothing while it reads.
            press(&mut app, KeyCode::F(5));
            assert!(app.archive_load.is_some() && matches!(app.dialog, Dialog::None));
            handle_key(&mut app, code, modifiers).unwrap();
            // Given up on, and on to Quit as from the panels.
            assert!(app.archive_load.is_none());
            assert!(matches!(app.dialog, Dialog::ConfirmQuit), "{code:?}");
            std::fs::remove_dir_all(&dir).unwrap();

            // With the editor's changes unsaved: asked about those first,
            // as from the panels.
            let (mut app, dir) = editing_beside_a_list("archive_read_quit_edited");
            archive::tests::zip_with(&dir.join("pack.zip"), &[("a.txt", b"a")]);
            press(&mut app, KeyCode::Tab);
            app.left.reload().unwrap();
            app.left.select_name("pack.zip");
            app.set_indexer(Arc::new(|_: &Path, cancel: &AtomicBool| {
                while !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(fs_ops::Cancelled.into())
            }));
            press(&mut app, KeyCode::Enter);
            assert!(app.archive_load.is_some());
            handle_key(&mut app, code, modifiers).unwrap();
            assert!(app.archive_load.is_none());
            assert!(
                matches!(
                    app.dialog,
                    Dialog::UnsavedChanges {
                        quit_after: true,
                        ..
                    }
                ),
                "{code:?}"
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    fn save_as_field(app: &App) -> String {
        match &app.dialog {
            Dialog::TextInput {
                kind: app::TextInputKind::SaveAs,
                field,
                ..
            } => field.text().to_string(),
            _ => panic!("no Save As dialog"),
        }
    }

    #[test]
    fn renamed_from_the_list_the_edited_file_is_saved_where_the_user_says() {
        let (mut app, dir) = editing_beside_a_list("list_rename_edited");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::F(2));
        for _ in 0.."a.txt".len() {
            press(&mut app, KeyCode::Backspace);
        }
        typed(&mut app, "c.txt");
        press(&mut app, KeyCode::Enter);
        // The editor stays on its file's old name, and says so.
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("a.txt"));
        assert!(app.error_dialog.take().unwrap().contains("renamed to"));
        // Ctrl+S asks where, suggesting the new name.
        press(&mut app, KeyCode::Tab);
        ctrl(&mut app, 's');
        assert_eq!(save_as_field(&app), "c.txt");
        // Taken (it's the renamed file): asked again before replacing it.
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.dialog, Dialog::ConfirmSaveAs { .. }));
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Enter);
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.path, dir.join("c.txt"));
        assert!(!editor.is_modified());
        assert_eq!(std::fs::read(dir.join("c.txt")).unwrap(), b"xjeden\ndwa\n");
        assert!(!dir.join("a.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deleted_from_the_list_the_edited_file_keeps_its_text_unsaved() {
        let (mut app, dir) = editing_beside_a_list("list_delete_edited");
        app.editor.as_mut().unwrap().mark_saved();
        app.use_trash = false;
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::F(8));
        app.confirm_dialog().unwrap();
        assert!(!dir.join("a.txt").exists());
        assert!(
            app.error_dialog
                .take()
                .unwrap()
                .contains("renamed or deleted")
        );
        assert!(app.editor.as_ref().unwrap().is_modified());
        // The note isn't said again on every refresh.
        app.refresh_from_disk();
        assert!(app.error_dialog.is_none());
        // Save: where? The old name; saving there brings the file back.
        press(&mut app, KeyCode::Tab);
        ctrl(&mut app, 's');
        assert_eq!(save_as_field(&app), "a.txt");
        press(&mut app, KeyCode::Enter);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"xjeden\ndwa\n");
        assert!(!app.editor.as_ref().unwrap().is_modified());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_changed_by_another_program_is_noticed_once() {
        let (mut app, dir) = editing_beside_a_list("outside_rename_edited");
        std::fs::rename(dir.join("a.txt"), dir.join("z.txt")).unwrap();
        // Missing once might be a program saving it anew: looked at again.
        app.refresh_from_disk();
        assert!(app.error_dialog.is_none());
        std::fs::rename(dir.join("z.txt"), dir.join("a.txt")).unwrap();
        app.refresh_from_disk();
        assert!(app.error_dialog.is_none(), "back: nothing to say");
        std::fs::rename(dir.join("a.txt"), dir.join("z.txt")).unwrap();
        app.refresh_from_disk();
        app.refresh_from_disk();
        let note = app.error_dialog.take().unwrap();
        assert!(note.contains("renamed or deleted"), "{note}");
        assert!(app.editor.as_ref().unwrap().is_modified());
        app.refresh_from_disk();
        assert!(app.error_dialog.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_replaced_by_another_one_is_noticed_and_saved_through_save_as() {
        let (mut app, dir) = editing_beside_a_list("outside_replace_edited");
        // Another program writes a new file over it, the way many save.
        // On Windows a file is told by its creation time, which ticks only
        // every ~16 ms: one made right after the first could share it.
        if cfg!(windows) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::fs::write(dir.join("new.tmp"), "theirs, longer\n").unwrap();
        std::fs::rename(dir.join("new.tmp"), dir.join("a.txt")).unwrap();
        app.refresh_from_disk();
        let note = app.error_dialog.take().unwrap();
        assert!(note.contains("replaced on disk"), "{note}");
        // Then deleted too: the text has no copy anywhere — unsaved.
        app.editor.as_mut().unwrap().mark_saved();
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        app.refresh_from_disk();
        app.refresh_from_disk();
        assert!(app.error_dialog.is_none(), "said once");
        assert!(app.editor.as_ref().unwrap().is_modified());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_mouse_gives_the_keyboard_to_what_it_clicks() {
        let (mut app, dir) = editing_beside_a_list("mouse_focus");
        app.left_pane_area = ratatui::layout::Rect::new(0, 1, 40, 20);
        app.editor_area = ratatui::layout::Rect::new(40, 1, 40, 20);
        app.editor_text_area = ratatui::layout::Rect::new(41, 2, 38, 15);
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, down, 5, 5);
        assert!(app.list_focus);
        mouse(&mut app, down, 43, 2);
        assert!(!app.list_focus);
        assert_eq!(
            app.editor.as_ref().unwrap().cursor(),
            editor::Pos::new(0, 2)
        );
        // The wheel scrolls what's under it, the keyboard staying put.
        mouse(&mut app, down, 5, 5);
        let before = app.left.selected;
        mouse(&mut app, MouseEventKind::ScrollDown, 50, 5);
        assert!(app.list_focus);
        assert_eq!(app.left.selected, before);
        // (Past the wheel's debounce.)
        std::thread::sleep(std::time::Duration::from_millis(30));
        mouse(&mut app, MouseEventKind::ScrollDown, 5, 5);
        assert!(app.list_focus);
        assert_eq!(app.left.selected, before + 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_mouse_under_the_lists_keyboard_leaves_the_editor_to_the_wheel() {
        let text: String = (0..60).map(|n| format!("line {n}\n")).collect();
        let (mut app, dir) = app_on_a_file("mouse_list_focus", &text, true);
        app.left_pane_area = ratatui::layout::Rect::new(0, 1, 40, 20);
        app.editor_area = ratatui::layout::Rect::new(40, 1, 40, 20);
        app.editor_text_area = ratatui::layout::Rect::new(41, 2, 38, 15);
        app.fn_key_tiles = vec![(
            ratatui::layout::Rect::new(48, 23, 7, 1),
            Some(Action::MkDir),
        )];
        app.editor.as_mut().unwrap().scroll_into_view(15, 38);
        press(&mut app, KeyCode::Tab);
        let cursor = app.editor.as_ref().unwrap().cursor();
        // A drag doesn't reach into the editor.
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 45, 5);
        assert_eq!(app.editor.as_ref().unwrap().cursor(), cursor);
        assert!(app.list_focus);
        // An F-key tile is the list's: F7 makes a directory there.
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 50, 23);
        assert!(matches!(app.dialog, Dialog::TextInput { .. }));
        app.cancel_dialog();
        // The wheel over the editor scrolls it, the keyboard staying put.
        let before = app.editor.as_ref().unwrap().snapshot();
        mouse(&mut app, MouseEventKind::ScrollDown, 50, 5);
        assert_ne!(app.editor.as_ref().unwrap().snapshot(), before);
        assert_eq!(app.editor.as_ref().unwrap().cursor(), cursor);
        assert!(app.list_focus);
        // A click into the text ends a quick search on the list, like Tab.
        ctrl(&mut app, 'f');
        assert!(app.quick_search.is_some());
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 43, 3);
        assert!(!app.list_focus && app.quick_search.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn edit(line: Option<usize>, file: Option<&str>) -> CliRequest {
        CliRequest::Edit {
            line,
            file: file.map(OsString::from),
        }
    }

    #[test]
    fn edit_mode_is_asked_for_by_flag_or_by_the_name_pce() {
        assert_eq!(parse_args(args(&["--edit"])), edit(None, None));
        assert_eq!(
            parse_args(args(&["--edit", "a.txt"])),
            edit(None, Some("a.txt"))
        );
        assert_eq!(
            parse_args(args(&["a.txt", "--edit"])),
            edit(None, Some("a.txt"))
        );
        assert_eq!(
            parse_args(args(&["--edit", "+12", "a"])),
            edit(Some(12), Some("a"))
        );
        // A `+` without a number is a name; a line without a file is fine.
        assert_eq!(parse_args(args(&["--edit", "+x"])), edit(None, Some("+x")));
        assert_eq!(parse_args(args(&["--edit", "+3"])), edit(Some(3), None));
        assert!(matches!(
            parse_args(args(&["--edit", "a", "b"])),
            CliRequest::Invalid(_)
        ));
        assert_eq!(parse_args(args(&["--edit", "-h"])), CliRequest::Help);
        // Run as `pce` (a link, or the launcher's child named so).
        assert_eq!(
            parse_cli(args(&["/usr/bin/pce", "+2", "f"])),
            edit(Some(2), Some("f"))
        );
        assert_eq!(parse_cli(args(&["pce.exe"])), edit(None, None));
        assert_eq!(
            parse_cli(args(&["peter-commander", "d"])),
            run(Some("d"), None)
        );
    }

    #[test]
    fn double_dash_ends_the_options_as_sudoedit_and_visudo_expect() {
        assert_eq!(
            parse_args(args(&["--edit", "--", "f"])),
            edit(None, Some("f"))
        );
        assert_eq!(
            parse_args(args(&["--edit", "+3", "--", "f"])),
            edit(Some(3), Some("f"))
        );
        // After `--`, a leading `-` (or `+`) is part of a name.
        assert_eq!(
            parse_args(args(&["--edit", "--", "-file"])),
            edit(None, Some("-file"))
        );
        assert_eq!(
            parse_args(args(&["--edit", "--", "+3"])),
            edit(None, Some("+3"))
        );
        assert_eq!(
            parse_args(args(&["--edit", "--", "-h"])),
            edit(None, Some("-h"))
        );
        assert_eq!(
            parse_cli(args(&["pce", "--", "/var/tmp/sudoers.XXXX"])),
            edit(None, Some("/var/tmp/sudoers.XXXX"))
        );
        assert_eq!(parse_args(args(&["--", "-dir"])), run(Some("-dir"), None));
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_isnt_utf8_is_a_name_not_a_crash() {
        use std::os::unix::ffi::OsStringExt;
        let latin2 = OsString::from_vec(b"zaba-\xbf.txt".to_vec());
        let parsed = parse_cli([OsString::from("pce"), latin2.clone()]);
        assert_eq!(
            parsed,
            CliRequest::Edit {
                line: None,
                file: Some(latin2.clone())
            }
        );
        let dir = std::env::temp_dir().join(format!("pc_test_pce_latin2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let editor = editor_for(Some(&dir.join(&latin2)), None).unwrap();
        assert!(editor.new_file);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pce_refuses_what_it_cant_edit_before_any_ui() {
        let dir = std::env::temp_dir().join(format!("pc_test_pce_refuse_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bin.dat"), b"\x00\x01").unwrap();
        std::fs::write(dir.join("latin2.txt"), b"\xb1").unwrap();
        let refused = |name: &str| editor_for(Some(&dir.join(name)), None);
        let why = |name: &str| refused(name).err().unwrap();
        assert!(why("bin.dat").contains("binary"));
        assert!(why("latin2.txt").contains("UTF-8"));
        assert!(refused("missing/new.txt").is_err(), "no such directory");
        // A new name in a directory that's there: an editor, nothing made.
        let editor = refused("new.txt").unwrap();
        assert!(editor.new_file && !dir.join("new.txt").exists());
        // +N: that line, or the last.
        std::fs::write(dir.join("lines.txt"), "a\nb\nc\n").unwrap();
        let path = dir.join("lines.txt");
        assert_eq!(
            editor_for(Some(&path), Some(2)).unwrap().cursor(),
            editor::Pos::new(1, 0)
        );
        assert_eq!(
            editor_for(Some(&path), Some(99)).unwrap().cursor(),
            editor::Pos::new(2, 0)
        );
        assert!(editor_for(None, None).unwrap().untitled);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `pce` on `dir/name` (made with `text` unless `None`).
    fn pce_on(dir_name: &str, name: &str, text: Option<&str>) -> (App, PathBuf) {
        let dir = fs_ops::test_dir(&format!("pc_test_pce_{dir_name}"));
        if let Some(text) = text {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let editor = editor_for(Some(&dir.join(name)), None).unwrap();
        let mut app = App::editor_only(editor).unwrap();
        app.clipboard = clipboard::Clipboard::internal();
        (app, dir)
    }

    #[test]
    fn pce_edits_a_commit_message_and_ends_when_closed() {
        let (mut app, dir) = pce_on("commit", "COMMIT_EDITMSG", Some("\n# Please enter...\n"));
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(dir.join("COMMIT_EDITMSG")).unwrap().ino()
        };
        let editor = app.editor.as_ref().unwrap();
        assert!(editor.full_screen && app.editor_only);
        let titles: Vec<&str> = app.menu_bar().iter().map(|c| c.title).collect();
        assert_eq!(titles, ["File", "Edit", "Options", "Command"]);
        let items: Vec<Action> = app
            .menu_bar()
            .iter()
            .flat_map(|c| c.items.iter().copied())
            .collect();
        assert!(!items.contains(&Action::ShowLogs) && items.contains(&Action::SaveAs));
        // Options as everywhere, with no panes or quick view to act on.
        app.split = 300;
        assert!(app.action_enabled(Action::Settings) && app.action_enabled(Action::WrapLines));
        assert!(!app.action_enabled(Action::HexView) && !app.action_enabled(Action::EqualPanes));
        typed(&mut app, "Fix the thing");
        ctrl(&mut app, 's');
        press(&mut app, KeyCode::Esc);
        assert!(app.should_quit, "closed: the program ends");
        assert_eq!(
            std::fs::read_to_string(dir.join("COMMIT_EDITMSG")).unwrap(),
            "Fix the thing\n# Please enter...\n"
        );
        // Written in place: the same file, as crontab -e requires.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                std::fs::metadata(dir.join("COMMIT_EDITMSG")).unwrap().ino(),
                inode
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pce_has_no_panes_to_switch_to_and_quits_without_asking_twice() {
        let (mut app, dir) = pce_on("keys", "a.txt", Some("x\n"));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.editor.as_ref().unwrap().lines()[0], "    x");
        assert!(!app.list_focus);
        press(&mut app, KeyCode::F(4));
        assert!(
            app.editor.as_ref().unwrap().full_screen,
            "F4: no pane to go to"
        );
        press(&mut app, KeyCode::F(1));
        assert_eq!(app.help_page, app::EDITOR_HELP_PAGE);
        press(&mut app, KeyCode::Esc);
        // Changed: F10 asks; Don't Save ends it, the file as it was.
        press(&mut app, KeyCode::F(10));
        assert!(app.dialog_is_unsaved_changes());
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        assert!(app.should_quit);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"x\n");
        // Unchanged: Ctrl+Q just quits, no "Really quit?".
        let (mut app, dir2) = pce_on("keys_clean", "a.txt", Some("x\n"));
        ctrl(&mut app, 'q');
        assert!(app.should_quit && matches!(app.dialog, Dialog::None));
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&dir2).unwrap();
    }

    #[test]
    fn pce_on_a_new_name_makes_the_file_only_when_saved() {
        let (mut app, dir) = pce_on("new", "new.txt", None);
        press(&mut app, KeyCode::Esc);
        assert!(app.should_quit && matches!(app.dialog, Dialog::None));
        assert!(!dir.join("new.txt").exists());
        let (mut app, _) = pce_on("new", "new.txt", None);
        typed(&mut app, "hi");
        ctrl(&mut app, 's');
        assert_eq!(std::fs::read(dir.join("new.txt")).unwrap(), b"hi\n");
        assert!(!app.editor.as_ref().unwrap().new_file);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pce_leaves_the_panes_saved_state_alone() {
        let config = std::env::temp_dir().join(format!("pc_test_pce_cfg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&config);
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("last_dirs"), "/left\n/right\n").unwrap();
        state::test_dir::set(Some(config.clone()));
        let (app, dir) = pce_on("state", "a.txt", Some("x"));
        let cwd = env::current_dir().unwrap();
        assert_eq!(
            (app.left.shown_path(), app.right.shown_path()),
            (cwd.clone(), cwd.clone())
        );
        app.save_state();
        assert_eq!(
            std::fs::read_to_string(config.join("last_dirs")).unwrap(),
            "/left\n/right\n"
        );
        assert!(!config.join("sort").exists());
        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pce_on_a_directory_starts_the_file_manager_there() {
        let dir = std::env::temp_dir().join(format!("pc_test_pce_dir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let start = |arg: &Path, line| start_for_edit(Some(arg), line);
        let left_pane = |start| match start {
            Ok(Start::Panes(dirs)) => dirs.left.expect("the left pane's directory"),
            Ok(Start::Editor(_)) => panic!("the editor, not the panes"),
            Err(message) => panic!("{message}"),
        };
        let real = dir.canonicalize().unwrap();
        assert_eq!(left_pane(start(&dir, None)), real);
        // `+N` means nothing for a directory.
        assert_eq!(
            left_pane(start(&dir.join("sub"), Some(3))),
            real.join("sub")
        );
        // A link to a directory is one.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("sub"), dir.join("link")).unwrap();
            assert_eq!(left_pane(start(&dir.join("link"), None)), real.join("sub"));
        }
        // `.`: where it's run.
        assert_eq!(
            left_pane(start_for_edit(Some(Path::new(".")), None)),
            env::current_dir().unwrap().canonicalize().unwrap()
        );
        // A file, or a name not there yet, is still the editor.
        assert!(matches!(
            start(&dir.join("a.txt"), None),
            Ok(Start::Editor(_))
        ));
        match start(&dir.join("new.txt"), None) {
            Ok(Start::Editor(editor)) => assert!(editor.new_file),
            _ => panic!("a new file in the editor"),
        }
        assert!(matches!(start_for_edit(None, None), Ok(Start::Editor(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pce_asks_before_saving_over_a_new_file_someone_else_made() {
        let (mut app, dir) = pce_on("new_taken", "new.txt", None);
        typed(&mut app, "mine");
        std::fs::write(dir.join("new.txt"), "theirs").unwrap();
        ctrl(&mut app, 's');
        assert!(matches!(app.dialog, Dialog::ConfirmSaveAs { .. }));
        press(&mut app, KeyCode::Esc);
        assert_eq!(std::fs::read(dir.join("new.txt")).unwrap(), b"theirs");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pce_on_a_new_name_isnt_taken_for_a_vanished_file() {
        let (mut app, dir) = pce_on("new_quiet", "new.txt", None);
        app.refresh_from_disk();
        app.refresh_from_disk();
        assert!(app.error_dialog.is_none());
        assert!(!app.editor.as_ref().unwrap().is_modified());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn pce_on_a_dangling_link_makes_its_target_and_keeps_the_link() {
        let dir = std::env::temp_dir().join(format!("pc_test_pce_link_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink("target.txt", dir.join("link.txt")).unwrap();
        let editor = editor_for(Some(&dir.join("link.txt")), None).unwrap();
        assert!(editor.new_file);
        let mut app = App::editor_only(editor).unwrap();
        typed(&mut app, "via link");
        ctrl(&mut app, 's');
        assert!(
            matches!(app.dialog, Dialog::None),
            "no Replace for its own file"
        );
        assert_eq!(
            std::fs::read(dir.join("target.txt")).unwrap(),
            b"via link\n"
        );
        assert!(
            std::fs::symlink_metadata(dir.join("link.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pce_refuses_big_unreadable_and_slashed_names() {
        let dir = std::env::temp_dir().join(format!("pc_test_pce_refuse2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let big = std::fs::File::create(dir.join("big.txt")).unwrap();
        big.set_len(editor::MAX_FILE_BYTES + 1).unwrap();
        let why = |path: &Path| editor_for(Some(path), None).err().unwrap();
        assert!(why(&dir.join("big.txt")).contains("10 MB"));
        assert!(why(Path::new(&format!("{}/new.txt/", dir.display()))).contains("cannot edit"));
        #[cfg(unix)]
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(dir.join("secret.txt"), "x").unwrap();
            std::fs::set_permissions(
                dir.join("secret.txt"),
                std::fs::Permissions::from_mode(0o000),
            )
            .unwrap();
            assert!(why(&dir.join("secret.txt")).contains("ermission"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pce_ends_in_failure_after_a_save_that_failed_part_way() {
        // /dev/full takes the open but no byte: a save that got going.
        let editor = Editor::from_bytes(PathBuf::from("/dev/full"), b"x")
            .ok()
            .unwrap();
        let mut app = App::editor_only(editor).unwrap();
        typed(&mut app, "y");
        ctrl(&mut app, 's');
        let error = app.error_dialog.take().unwrap();
        assert!(error.contains("may be damaged"), "{error}");
        assert_eq!(app.damaged_file.as_deref(), Some(Path::new("/dev/full")));
        // Quitting without a save that works: still failed, for main to say.
        ctrl(&mut app, 'q');
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        assert!(app.should_quit);
        assert!(app.damaged_file.is_some());
    }

    fn draw_screen(app: &mut App) -> ratatui::Terminal<ratatui::backend::TestBackend> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        terminal
    }

    /// Where the last drawn dialog put `hit`, and what's written there.
    fn dialog_tile(
        app: &App,
        terminal: &ratatui::Terminal<ratatui::backend::TestBackend>,
        hit: DialogHit,
    ) -> (ratatui::layout::Rect, String) {
        let (rect, _) = *app
            .dialog_tiles
            .iter()
            .find(|(_, h)| *h == hit)
            .unwrap_or_else(|| panic!("no {hit:?} among {:?}", app.dialog_tiles));
        let buf = terminal.backend().buffer();
        let text = (rect.x..rect.right())
            .map(|x| buf[(x, rect.y)].symbol().to_string())
            .collect();
        (rect, text)
    }

    /// Draws, then clicks the middle of `hit`.
    fn click_hit(app: &mut App, hit: DialogHit) -> String {
        let terminal = draw_screen(app);
        let (rect, text) = dialog_tile(app, &terminal, hit);
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(app, down, rect.x + rect.width / 2, rect.y);
        text
    }

    #[test]
    fn quit_dialog_buttons_take_clicks_and_the_rest_of_the_screen_does_not() {
        for classic in [true, false] {
            let (mut app, dir) = app_on_a_file("click_quit", "x\n", false);
            app.classic_style = classic;
            app.run_action(Action::Quit).unwrap();
            assert!(matches!(app.dialog, Dialog::ConfirmQuit));
            let terminal = draw_screen(&mut app);
            let (quit, text) = dialog_tile(&app, &terminal, DialogHit::Button(0));
            assert_eq!(text, "[ Quit ]");
            assert_eq!(
                dialog_tile(&app, &terminal, DialogHit::Button(1)).1,
                "[ Cancel ]"
            );
            // Beside a button, on the panes, on the F-key bar: nothing.
            let down = MouseEventKind::Down(MouseButton::Left);
            for (column, row) in [(quit.x - 1, quit.y), (2, 2), (76, 23), (2, 0)] {
                mouse(&mut app, down, column, row);
                assert!(matches!(app.dialog, Dialog::ConfirmQuit));
                assert!(!app.menu_open && !app.should_quit);
            }
            assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Cancel ]");
            assert!(matches!(app.dialog, Dialog::None) && !app.should_quit);

            app.run_action(Action::Quit).unwrap();
            click_hit(&mut app, DialogHit::Button(0));
            assert!(app.should_quit);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_click_on_a_field_gives_it_the_keyboard_and_ok_goes_ahead() {
        let (mut app, dir) = app_on_a_file("click_mkdir", "x\n", false);
        app.run_action(Action::MkDir).unwrap();
        press(&mut app, KeyCode::Down);
        let editing = |app: &App| matches!(app.dialog, Dialog::TextInput { editing: true, .. });
        assert!(!editing(&app));
        click_hit(&mut app, DialogHit::Field);
        assert!(editing(&app));
        for c in "nowy".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(mkdir_field(&app), "nowy");
        // OK from the field: the button is chosen, then pressed.
        assert_eq!(click_hit(&mut app, DialogHit::Button(0)), "[ OK ]");
        assert!(matches!(app.dialog, Dialog::None));
        assert!(dir.join("nowy").is_dir());

        app.run_action(Action::MkDir).unwrap();
        press(&mut app, KeyCode::Char('z'));
        click_hit(&mut app, DialogHit::Button(1));
        assert!(matches!(app.dialog, Dialog::None));
        assert!(!dir.join("z").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pack_formats_take_clicks() {
        let (mut app, dir) = app_on_a_file("click_pack", "text", false);
        app.open_menu_at(0);
        let items = app.menu_bar()[0].items;
        app.menu_item = items.iter().position(|&a| a == Action::Pack).unwrap();
        press(&mut app, KeyCode::Enter);
        let pack = |app: &App| match &app.dialog {
            Dialog::Pack(pack) => (pack.field.text().to_string(), pack.editing, pack.on_format),
            _ => panic!("no Pack dialog"),
        };
        assert_eq!(click_hit(&mut app, DialogHit::Choice(1)), "( ) tar.gz");
        assert_eq!(pack(&app), ("a.txt.tar.gz".to_string(), false, true));
        assert_eq!(click_hit(&mut app, DialogHit::Choice(0)), "( ) zip");
        assert_eq!(pack(&app), ("a.txt.zip".to_string(), false, true));
        click_hit(&mut app, DialogHit::Field);
        assert_eq!(pack(&app), ("a.txt.zip".to_string(), true, false));
        assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Cancel ]");
        assert!(matches!(app.dialog, Dialog::None));
        assert!(!dir.join("a.txt.zip").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_info_preset_takes_clicks_on_its_halves() {
        let (mut app, dir) = app_on_a_file("click_preset", "x\n", false);
        app.git_available = true;
        let before = (app.column_headers, app.line_numbers, app.readable_diffs);
        app.run_action(Action::Settings).unwrap();
        // Off the top row first, so the click has to select it.
        app.settings_move_down();
        let right = click_hit(&mut app, DialogHit::Setting { row: 0, side: 1 });
        assert!(right.contains("Minimum info"), "{right:?}");
        assert!(matches!(app.dialog, Dialog::Settings { selected: 0, .. }));
        assert_eq!(app.info_preset(), Some(false));
        assert!(!app.column_headers && !app.line_numbers && app.readable_diffs);
        let left = click_hit(&mut app, DialogHit::Setting { row: 0, side: 0 });
        assert!(left.contains("Full info"), "{left:?}");
        assert_eq!(app.info_preset(), Some(true));
        assert!(app.column_headers && app.line_numbers && !app.readable_diffs);
        assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Cancel ]");
        assert_eq!(
            (app.column_headers, app.line_numbers, app.readable_diffs),
            before
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_switches_take_clicks_and_cancel_puts_them_back() {
        let (mut app, dir) = app_on_a_file("click_settings", "x\n", false);
        let row = app::SettingItem::ALL
            .iter()
            .position(|&item| item == app::SettingItem::MouseCapture)
            .unwrap();
        let before = app.mouse_capture;
        app.run_action(Action::Settings).unwrap();
        let left = click_hit(&mut app, DialogHit::Setting { row, side: 0 });
        assert!(left.contains("Terminal mouse"), "{left:?}");
        assert!(!app.mouse_capture);
        assert!(matches!(app.dialog, Dialog::Settings { selected, .. } if selected == row));
        let right = click_hit(&mut app, DialogHit::Setting { row, side: 1 });
        assert!(right.contains("App mouse clicks"), "{right:?}");
        assert!(app.mouse_capture);
        click_hit(&mut app, DialogHit::Setting { row, side: 0 });
        assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Cancel ]");
        assert!(matches!(app.dialog, Dialog::None));
        assert_eq!(app.mouse_capture, before);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unsaved_changes_buttons_take_clicks() {
        let (mut app, dir) = editing_beside_a_list("click_unsaved");
        press(&mut app, KeyCode::F(10));
        assert!(app.dialog_is_unsaved_changes());
        assert_eq!(click_hit(&mut app, DialogHit::Button(2)), "[ Cancel ]");
        assert!(matches!(app.dialog, Dialog::None));
        assert!(app.editor.is_some() && !app.should_quit);
        press(&mut app, KeyCode::F(10));
        assert_eq!(click_hit(&mut app, DialogHit::Button(1)), "[ Don't Save ]");
        assert!(app.should_quit);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "jeden\ndwa\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An error over a dialog takes the clicks; its OK leaves the dialog.
    #[test]
    fn the_error_box_on_top_takes_the_clicks() {
        let (mut app, dir) = app_on_a_file("click_error", "x\n", false);
        app.run_action(Action::Quit).unwrap();
        app.set_error("Coś nie tak".to_string());
        let terminal = draw_screen(&mut app);
        assert_eq!(app.dialog_tiles.len(), 1);
        assert_eq!(
            dialog_tile(&app, &terminal, DialogHit::Button(0)).1,
            "[ OK ]"
        );
        click_hit(&mut app, DialogHit::Button(0));
        assert!(app.error_dialog.is_none());
        assert!(matches!(app.dialog, Dialog::ConfirmQuit) && !app.should_quit);
        // Closed, nothing is left to click.
        app.dialog = Dialog::None;
        draw_screen(&mut app);
        assert!(app.dialog_tiles.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A listing with a directory and more files than the pane shows.
    fn app_on_a_long_list(name: &str) -> (App, PathBuf) {
        let (mut app, dir) = app_on_a_file(name, "x\n", false);
        std::fs::create_dir(dir.join("sub")).unwrap();
        for n in 0..30 {
            std::fs::write(dir.join(format!("f{n:02}.txt")), "").unwrap();
        }
        app.left.reload().unwrap();
        app.right = pane::Pane::new(dir.clone(), false).unwrap();
        (app, dir)
    }

    /// Where the last drawn frame put entry `idx` of `side`'s listing (as
    /// `selected` counts), and the text of its row there.
    fn pane_row(
        app: &App,
        terminal: &ratatui::Terminal<ratatui::backend::TestBackend>,
        side: app::Side,
        idx: usize,
    ) -> (u16, u16, String) {
        let hits = app.pane_hits(side);
        let n = hits
            .targets
            .iter()
            .position(|&target| target == Some(idx))
            .unwrap_or_else(|| panic!("row {idx} not shown in {:?}", hits.targets));
        let y = hits.rows.y + n as u16;
        let buf = terminal.backend().buffer();
        let text = (hits.rows.x..hits.rows.right())
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect();
        (hits.rows.x + 1, y, text)
    }

    /// Draws, then clicks entry `idx` of `side`'s listing with `button`;
    /// says what the row read.
    fn click_row(app: &mut App, side: app::Side, idx: usize, button: MouseButton) -> String {
        let terminal = draw_screen(app);
        let (column, row, text) = pane_row(app, &terminal, side, idx);
        mouse(app, MouseEventKind::Down(button), column, row);
        text
    }

    fn entry_index(pane: &pane::Pane, name: &str) -> usize {
        pane.entries.iter().position(|e| e.name == name).unwrap()
    }

    #[test]
    fn a_click_puts_the_cursor_on_a_row_and_a_double_click_opens_it() {
        let (mut app, dir) = app_on_a_long_list("click_rows");
        let left = app::Side::Left;
        // Scrolled down: the click goes by what's on the screen.
        press(&mut app, KeyCode::End);
        draw_screen(&mut app);
        assert!(app.left_list_state.offset() > 0);
        let f20 = entry_index(&app.left, "f20.txt");
        assert!(click_row(&mut app, left, f20, MouseButton::Left).contains("f20.txt"));
        assert_eq!(app.left.selected, f20);

        // What's typed on the command line stays there, not run.
        app.command_line = "echo".to_string();
        let sub = entry_index(&app.left, "sub");
        press(&mut app, KeyCode::Home);
        assert!(click_row(&mut app, left, sub, MouseButton::Left).contains("sub"));
        assert_eq!(app.left.real_dir(), dir.as_path());
        // Too late for a double click: just a click again.
        let (at, _, _) = app.last_click.as_mut().unwrap();
        *at -= DOUBLE_CLICK + Duration::from_millis(1);
        click_row(&mut app, left, sub, MouseButton::Left);
        assert_eq!(app.left.real_dir(), dir.as_path());
        click_row(&mut app, left, sub, MouseButton::Left);
        assert_eq!(app.left.real_dir(), dir.join("sub").as_path());
        assert_eq!(app.command_line, "echo");
        // A third click is a first one again.
        std::fs::write(dir.join("sub/b.txt"), "").unwrap();
        app.left.reload().unwrap();
        assert!(click_row(&mut app, left, 1, MouseButton::Left).contains("b.txt"));
        assert_eq!(app.left.real_dir(), dir.join("sub").as_path());
        assert_eq!(app.left.selected_entry().unwrap().name, "b.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A double click on a text file edits it, as F4 does; on anything
    /// else it does what Enter does.
    #[test]
    fn a_double_click_edits_a_text_file_and_opens_the_rest_as_enter() {
        let (mut app, dir) = app_on_a_file("double_click_edit", "kot\n", false);
        std::fs::write(dir.join("b.bin"), b"\0\x01").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        app.left.reload().unwrap();
        let left = app::Side::Left;
        let double = |app: &mut App, name: &str| {
            let idx = entry_index(&app.left, name);
            click_row(app, left, idx, MouseButton::Left);
            assert!(click_row(app, left, idx, MouseButton::Left).contains(name));
        };
        // Binary: as Enter, nothing (and no complaint).
        double(&mut app, "b.bin");
        assert!(app.editor.is_none() && app.error_dialog.is_none());
        double(&mut app, "a.txt");
        let editor = app.editor.as_ref().expect("a.txt in the editor");
        assert_eq!(editor.file_name(), "a.txt");
        app.run_action(Action::Close).unwrap();
        assert!(app.editor.is_none());
        // A directory: in, as ever.
        double(&mut app, "sub");
        assert_eq!(app.left.real_dir(), dir.join("sub").as_path());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Enter on a text file edits it too, as F4 does — unless something is
    /// typed on the command line, which Enter runs instead; on a binary
    /// file it still does nothing.
    #[test]
    fn enter_edits_a_text_file_unless_the_command_line_has_something() {
        let (mut app, dir) = app_on_a_file("enter_edit", "kot\n", false);
        std::fs::write(dir.join("b.bin"), b"\0\x01").unwrap();
        app.left.reload().unwrap();
        app.left.select_name("b.bin");
        press(&mut app, KeyCode::Enter);
        assert!(app.editor.is_none() && app.error_dialog.is_none());
        assert!(app.external_request.is_none());

        app.left.select_name("a.txt");
        app.command_line = "true".to_string();
        press(&mut app, KeyCode::Enter);
        assert!(app.editor.is_none(), "the command line runs instead");
        assert!(app.command_line.is_empty());
        app.external_request = None;

        press(&mut app, KeyCode::Enter);
        let editor = app.editor.as_ref().expect("a.txt in the editor");
        assert_eq!(editor.file_name(), "a.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A program: Enter runs it, as ever (NC); a double click edits a text
    /// one (a script, or any file where everything is executable) and runs
    /// a binary one.
    #[cfg(unix)]
    #[test]
    fn enter_runs_a_program_and_a_double_click_edits_a_script() {
        use std::os::unix::fs::PermissionsExt;
        let (mut app, dir) = app_on_a_file("enter_program", "kot\n", false);
        let executable = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        executable("build.sh", b"#!/bin/sh\necho hi\n");
        executable("prog", b"\x7fELF\0\x01\x02");
        app.left.reload().unwrap();
        let left = app::Side::Left;
        let run = |app: &mut App| match app.external_request.take() {
            Some(ExternalRequest::Shell { command, .. }) => command,
            _ => panic!("expected a run"),
        };

        app.left.select_name("build.sh");
        press(&mut app, KeyCode::Enter);
        assert!(app.editor.is_none());
        assert_eq!(run(&mut app), "./build.sh");

        let double = |app: &mut App, name: &str| {
            let idx = entry_index(&app.left, name);
            click_row(app, left, idx, MouseButton::Left);
            assert!(click_row(app, left, idx, MouseButton::Left).contains(name));
        };
        double(&mut app, "prog");
        assert!(app.editor.is_none());
        assert_eq!(run(&mut app), "./prog");

        double(&mut app, "build.sh");
        assert!(app.external_request.is_none());
        let editor = app.editor.as_ref().expect("build.sh in the editor");
        assert_eq!(editor.file_name(), "build.sh");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A click on the path in a pane's top border copies it; in the Changes
    /// view, the repository's root.
    #[test]
    fn a_click_on_a_panes_path_copies_it() {
        let (mut app, dir) = app_on_a_file("click_title", "x\n", false);
        app.active = app::Side::Right;
        draw_screen(&mut app);
        let title = app.pane_hits(app::Side::Left).title;
        assert!(title.width > 0);
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, down, title.x + title.width - 1, title.y);
        assert_eq!(app.active, app::Side::Left, "and it has the keyboard");
        let path = dir.to_string_lossy().into_owned();
        assert_eq!(app.clipboard.paste(), path);
        // Said in passing, no popup to close.
        assert!(app.error_dialog.is_none());
        assert_eq!(app.flash.as_ref().unwrap().0, format!("Copied: {path}"));
        // Past the path, on the border: nothing copied.
        app.clipboard.copy(String::new());
        draw_screen(&mut app);
        mouse(&mut app, down, title.x + title.width, title.y);
        assert_eq!(app.clipboard.paste(), "");

        let root = std::env::temp_dir().join("pc_click_title_repo");
        let mut status = git::parse_status(b"# branch.oid abc\0? a.txt\0");
        status.root = root.clone();
        app.left.git.set_view(&dir, status, "");
        app.left.open_changes();
        draw_screen(&mut app);
        let title = app.pane_hits(app::Side::Left).title;
        mouse(&mut app, down, title.x, title.y);
        assert_eq!(app.clipboard.paste(), root.to_string_lossy());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A click on the path in the quick view's title copies the full path
    /// of the file shown — in the Changes view, the changed file's — and
    /// gives the quick view the keyboard.
    #[test]
    fn a_click_on_the_quick_views_path_copies_the_file_shown() {
        let (mut app, dir) = app_on_a_file("click_preview_title", "x\n", false);
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view && !app.preview_focus);
        draw_screen(&mut app);
        let title = app.preview_title;
        assert!(title.width > 0);
        assert!(app.right_pane_area.contains(title.as_position()));
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, down, title.x, title.y);
        assert!(app.preview_focus, "it has the keyboard");
        let file = dir.join("a.txt").to_string_lossy().into_owned();
        assert_eq!(app.clipboard.paste(), file);
        assert!(app.error_dialog.is_none());
        // Past the path, on the border: nothing more.
        app.clipboard.copy(String::new());
        draw_screen(&mut app);
        mouse(&mut app, down, title.x + title.width, title.y);
        assert_eq!(app.clipboard.paste(), "");

        // A diff in the Changes view: the changed file, under the root.
        let root = std::env::temp_dir().join("pc_click_preview_title_repo");
        let mut status = git::parse_status(b"# branch.oid abc\0? a.txt\0");
        status.root = root.clone();
        app.left.git.set_view(&dir, status, "");
        app.left.open_changes();
        draw_screen(&mut app);
        let title = app.preview_title;
        mouse(&mut app, down, title.x, title.y);
        assert_eq!(app.clipboard.paste(), root.join("a.txt").to_string_lossy());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A click on the path in the editor's title copies the edited file's
    /// full path and gives the editor the keyboard; an untitled text has
    /// none to copy.
    #[test]
    fn a_click_on_the_editors_path_copies_it() {
        let (mut app, dir) = app_on_a_file("click_editor_title", "x\n", true);
        press(&mut app, KeyCode::Tab);
        assert!(app.list_focus);
        draw_screen(&mut app);
        let title = app.editor_title;
        assert!(title.width > 0);
        assert!(app.editor_area.contains(title.as_position()));
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, down, title.x + title.width - 1, title.y);
        assert!(!app.list_focus, "the editor has the keyboard");
        let file = dir.join("a.txt").to_string_lossy().into_owned();
        assert_eq!(app.clipboard.paste(), file);
        assert_eq!(app.flash.as_ref().unwrap().0, format!("Copied: {file}"));

        // Full screen alike.
        app.clipboard.copy(String::new());
        app.editor.as_mut().unwrap().full_screen = true;
        draw_screen(&mut app);
        let title = app.editor_title;
        assert!(title.width > 0);
        mouse(&mut app, down, title.x, title.y);
        assert_eq!(app.clipboard.paste(), file);

        app.clipboard.copy(String::new());
        app.editor.as_mut().unwrap().untitled = true;
        draw_screen(&mut app);
        assert_eq!(app.editor_title, ratatui::layout::Rect::default());
        app.copy_editor_title_path();
        assert_eq!(app.clipboard.paste(), "");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A flash message shows on the bottom row, over the F-key bar (whose
    /// tiles take no clicks meanwhile), and goes by itself in time, or with
    /// the next key or click.
    #[test]
    fn a_flash_message_shows_on_the_bottom_row_and_goes_by_itself() {
        let (mut app, dir) = app_on_a_file("flash", "x\n", false);
        let bottom = |terminal: &ratatui::Terminal<ratatui::backend::TestBackend>| {
            let buf = terminal.backend().buffer();
            (0..buf.area.width)
                .map(|x| buf[(x, buf.area.height - 1)].symbol())
                .collect::<String>()
        };
        app.flash("Copied: /tmp/x".to_string());
        let terminal = draw_screen(&mut app);
        assert!(
            bottom(&terminal).starts_with(" Copied: /tmp/x"),
            "{}",
            bottom(&terminal)
        );
        assert!(app.fn_key_tiles.is_empty());
        // The time it's waited for, then gone.
        let now = Instant::now();
        let left = app.flash_left(now).unwrap();
        assert!(left <= app::FLASH_FOR && left > Duration::ZERO);
        app.expire_flash(now);
        assert!(app.flash.is_some());
        app.expire_flash(now + app::FLASH_FOR);
        assert!(app.flash.is_none());
        let terminal = draw_screen(&mut app);
        assert!(!bottom(&terminal).contains("Copied"));
        assert!(!app.fn_key_tiles.is_empty());

        // A long one keeps what it is and the path's end.
        let long = format!("Copied: /{}/end.txt", "d".repeat(100));
        app.flash(long);
        let row = bottom(&draw_screen(&mut app));
        assert!(row.starts_with(" Copied: \u{2026}"), "{row}");
        assert!(row.trim_end().ends_with("/end.txt"), "{row}");

        // Over the full-screen editor's bottom border too.
        app.run_action(Action::Edit).unwrap();
        app.editor.as_mut().unwrap().full_screen = true;
        app.flash("Copied: /tmp/x".to_string());
        assert!(bottom(&draw_screen(&mut app)).starts_with(" Copied: /tmp/x"));

        // A key or a click takes it away; a wheel or a move doesn't.
        mouse(&mut app, MouseEventKind::Moved, 5, 5);
        mouse(&mut app, MouseEventKind::ScrollDown, 5, 5);
        assert!(app.flash.is_some());
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 5, 5);
        assert!(app.flash.is_none());
        app.flash("Copied: /tmp/x".to_string());
        press(&mut app, KeyCode::Down);
        assert!(app.flash.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_click_on_the_other_pane_gives_it_the_keyboard_and_a_right_click_tags() {
        let (mut app, dir) = app_on_a_long_list("click_other_pane");
        let right = app::Side::Right;
        let f03 = entry_index(&app.right, "f03.txt");
        assert!(click_row(&mut app, right, f03, MouseButton::Left).contains("f03.txt"));
        assert_eq!(app.active, right);
        assert_eq!(app.right.selected, f03);

        // Tagged and untagged, the cursor staying where it was; `..` never.
        let f05 = entry_index(&app.right, "f05.txt");
        click_row(&mut app, right, f05, MouseButton::Right);
        assert_eq!(app.right.selected, f03);
        assert!(app.right.marked.contains("f05.txt"));
        click_row(&mut app, right, f05, MouseButton::Right);
        assert!(app.right.marked.is_empty());
        click_row(&mut app, right, 0, MouseButton::Right);
        assert!(app.right.marked.is_empty() && app.right.selected == f03);

        // Back on the left pane's border: it gets the keyboard, its cursor
        // stays where it was.
        let selected = app.left.selected;
        draw_screen(&mut app);
        let area = app.left_pane_area;
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            area.x,
            area.y,
        );
        assert_eq!(app.active, app::Side::Left);
        assert_eq!(app.left.selected, selected);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_click_on_a_column_header_sorts_by_it_and_again_the_other_way() {
        let (mut app, dir) = app_on_a_long_list("click_headers");
        app.active = app::Side::Right;
        let header = |app: &mut App, key: pane::SortKey| {
            let terminal = draw_screen(app);
            let &(rect, _) = app
                .pane_hits(app::Side::Left)
                .headers
                .iter()
                .find(|(_, k)| *k == key)
                .unwrap();
            let buf = terminal.backend().buffer();
            let text: String = (rect.x..rect.right())
                .map(|x| buf[(x, rect.y)].symbol().to_string())
                .collect();
            let down = MouseEventKind::Down(MouseButton::Left);
            mouse(app, down, rect.x + rect.width / 2, rect.y);
            text
        };
        assert_eq!(header(&mut app, pane::SortKey::Size).trim(), "Size");
        assert_eq!(app.active, app::Side::Left);
        assert_eq!(app.left.sort_key, pane::SortKey::Size);
        let reversed = app.left.sort_reversed;
        assert!(header(&mut app, pane::SortKey::Size).contains("Size"));
        assert_ne!(app.left.sort_reversed, reversed);
        assert!(header(&mut app, pane::SortKey::Modified).contains("Date"));
        assert_eq!(app.left.sort_key, pane::SortKey::Modified);
        assert!(header(&mut app, pane::SortKey::Name).contains("Name"));
        assert_eq!(app.left.sort_key, pane::SortKey::Name);
        assert_eq!(app.right.sort_key, pane::SortKey::Name);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_click_on_the_quick_view_gives_it_the_keyboard_and_nothing_else() {
        let (mut app, dir) = app_on_a_long_list("click_quick_view");
        press(&mut app, KeyCode::F(3));
        assert!(app.quick_view && !app.preview_focus);
        draw_screen(&mut app);
        assert!(app.pane_hits(app::Side::Right).targets.is_empty());
        let area = app.right_pane_area;
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, down, area.x + 5, area.y + 3);
        assert!(app.preview_focus);
        assert_eq!(app.active, app::Side::Left);
        let f01 = entry_index(&app.left, "f01.txt");
        click_row(&mut app, app::Side::Left, f01, MouseButton::Left);
        assert!(!app.preview_focus);
        assert_eq!(app.left.selected, f01);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Group headers take no clicks, nor does a right click,
    /// a double click goes into a commit and out by its `..`, and to a file.
    #[test]
    fn the_changes_view_rows_take_clicks() {
        use crate::git::{Commit, Kind};
        use crate::git_diff::CommitFile;
        let (mut app, dir) = app_on_a_file("click_changes", "x\n", false);
        std::fs::write(dir.join("new.txt"), "").unwrap();
        let mut status = crate::git::parse_status(
            b"# branch.oid abc\0# branch.head master\0# branch.upstream origin/master\0\
# branch.ab +1 -0\0\
1 M. N... 1 1 1 a a a.txt\0? new.txt\0",
        );
        status.root = dir.clone();
        let commit = Commit {
            hash: "d1cd5790000".into(),
            short: "d1cd579".into(),
            parent: Some("p".into()),
            subject: "Short one".into(),
        };
        status.unpushed = vec![commit.clone()];
        app.left.git.set_view(&dir, status, "");
        app.left.open_changes();
        let left = app::Side::Left;
        let selected = |app: &App| app.left.changes.as_ref().unwrap().selected;

        let terminal = draw_screen(&mut app);
        let hits = app.pane_hits(left).clone();
        assert_eq!(
            hits.targets[..6],
            [None, Some(0), None, Some(1), None, Some(2)]
        );
        // On the "Untracked (1)" header: nothing.
        let down = MouseEventKind::Down(MouseButton::Left);
        let (_, row, _) = pane_row(&app, &terminal, left, 1);
        mouse(&mut app, down, hits.rows.x + 1, row - 1);
        assert_eq!(selected(&app), 0);
        click_row(&mut app, left, 1, MouseButton::Right);
        assert_eq!(selected(&app), 0);
        let text = click_row(&mut app, left, 2, MouseButton::Left);
        assert!(text.contains("d1cd579 Short one"), "{text:?}");
        assert_eq!(selected(&app), 2);
        click_row(&mut app, left, 2, MouseButton::Left);
        let entered = app.left.changes.as_mut().unwrap().commit.as_mut();
        // Done with git before its directory goes.
        entered.expect("the commit entered").wait();

        app.left.changes.as_mut().unwrap().commit = Some(pane::CommitView::with_files(
            commit,
            vec![CommitFile {
                path: "a.txt".into(),
                orig_path: None,
                letter: 'M',
                kind: Kind::Modified,
            }],
        ));
        let view = |app: &App| {
            let changes = app.left.changes.as_ref().unwrap();
            changes.commit.as_ref().map(|view| view.selected)
        };
        assert!(click_row(&mut app, left, 1, MouseButton::Left).contains("a.txt"));
        assert_eq!(view(&app), Some(1));
        assert!(click_row(&mut app, left, 0, MouseButton::Left).contains(".."));
        click_row(&mut app, left, 0, MouseButton::Left);
        assert_eq!(view(&app), None);
        assert_eq!(selected(&app), 2);

        // A double click on a file: the listing, on it.
        click_row(&mut app, left, 0, MouseButton::Left);
        click_row(&mut app, left, 0, MouseButton::Left);
        assert!(!app.left.in_changes());
        assert_eq!(app.left.selected_entry().unwrap().name, "a.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn help_pages_and_the_logs_close_take_clicks() {
        let (mut app, dir) = app_on_a_file("click_help", "x\n", false);
        app.run_action(Action::Help).unwrap();
        assert_eq!(click_hit(&mut app, DialogHit::Page(2)), "\u{25cb}");
        assert_eq!(app.help_page, 2);
        assert_eq!(click_hit(&mut app, DialogHit::Page(1)), "\u{2190}");
        assert_eq!(app.help_page, 1);
        assert_eq!(click_hit(&mut app, DialogHit::Page(1)), "\u{25cf}");
        // Each mark, both arrows and the words.
        assert_eq!(app.dialog_tiles.len(), ui::HELP_PAGE_COUNT + 3);
        let (_, next) = app.dialog_tiles[ui::HELP_PAGE_COUNT + 1];
        assert_eq!(next, DialogHit::Page(2));
        click_hit(&mut app, DialogHit::Page(2));
        assert_eq!(app.help_page, 2);
        // Outside the box: still open.
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 0, 12);
        assert!(app.help_open);
        assert_eq!(
            click_hit(&mut app, DialogHit::Close),
            "any other key closes"
        );
        assert!(!app.help_open);

        app.run_action(Action::ShowLogs).unwrap();
        assert!(click_hit(&mut app, DialogHit::Close).starts_with("Any key closes"));
        assert!(!app.logs_open);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// With the editor beside the list, a click on the list's rows works
    /// them as without it, and one on the editor's border gives it the
    /// keyboard back; the edit is kept all along.
    #[test]
    fn the_list_beside_the_editor_takes_row_clicks() {
        let (mut app, dir) = editing_beside_a_list("click_beside_editor");
        let left = app::Side::Left;
        let b = entry_index(&app.left, "b.txt");
        assert!(click_row(&mut app, left, b, MouseButton::Left).contains("b.txt"));
        assert!(app.list_focus);
        assert_eq!(app.left.selected, b);
        click_row(&mut app, left, b, MouseButton::Right);
        assert!(app.left.marked.contains("b.txt"));
        assert_eq!(app.left.selected, b);
        let area = app.editor_area;
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, down, area.x + area.width / 2, area.y);
        assert!(!app.list_focus);
        let editor = app.editor.as_ref().unwrap();
        assert!(editor.is_modified() && editor.file_name() == "a.txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The screen's text, row by row.
    fn screen_rows(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> Vec<String> {
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn dragging_the_divider_moves_it_and_keeps_it_for_the_next_start() {
        let config = std::env::temp_dir().join(format!("pc_test_split_cfg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&config);
        std::fs::create_dir_all(&config).unwrap();
        state::test_dir::set(Some(config.clone()));
        let (mut app, dir) = app_on_a_long_list("drag_split");
        app.active = app::Side::Right;
        let (left_selected, right_selected) = (app.left.selected, app.right.selected);
        draw_screen(&mut app);
        let handle = app.split_handle;
        assert_eq!((handle.x, handle.width), (39, 2));
        assert_eq!(app.left_pane_area.width, 40);

        // Pressed on a row's height: no row picked, no focus moved.
        let down = MouseEventKind::Down(MouseButton::Left);
        let drag = MouseEventKind::Drag(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);
        mouse(&mut app, down, 39, 5);
        assert_eq!(
            (app.left.selected, app.right.selected),
            (left_selected, right_selected)
        );
        assert_eq!(app.active, app::Side::Right);
        mouse(&mut app, drag, 55, 6);
        draw_screen(&mut app);
        // The left side's border went where the pointer is, drawn live.
        assert_eq!(app.left_pane_area.width, 56);
        assert_eq!(app.right_pane_area.x, 56);
        assert!(!config.join("split").exists(), "saved on release");
        mouse(&mut app, up, 55, 6);
        assert_eq!(app.split_drag, None);
        let saved = std::fs::read_to_string(config.join("split")).unwrap();
        assert_eq!(saved.trim(), app.split.to_string());
        assert_eq!(App::new().unwrap().split, app.split);

        // Grabbed by the right side's border: no jump on the press.
        draw_screen(&mut app);
        mouse(&mut app, down, 56, 3);
        mouse(&mut app, drag, 56, 3);
        mouse(&mut app, up, 56, 3);
        draw_screen(&mut app);
        assert_eq!(app.left_pane_area.width, 56);

        // Each side keeps its minimum width, however far the drag goes.
        mouse(&mut app, down, 55, 3);
        mouse(&mut app, drag, 2, 3);
        draw_screen(&mut app);
        assert_eq!(app.left_pane_area.width, ui::MIN_SIDE_WIDTH);
        mouse(&mut app, drag, 79, 3);
        draw_screen(&mut app);
        assert_eq!(app.right_pane_area.width, ui::MIN_SIDE_WIDTH);
        // Back to the middle: equal again, so Options > Equal Panes is greyed.
        mouse(&mut app, drag, 39, 3);
        mouse(&mut app, up, 39, 3);
        assert_eq!(app.split, app::EQUAL_SPLIT);
        assert!(!app.action_enabled(Action::EqualPanes));
        // Options > Equal Panes is kept as well.
        app.set_split(700);
        app.run_action(Action::EqualPanes).unwrap();
        let saved = std::fs::read_to_string(config.join("split")).unwrap();
        assert_eq!(saved.trim(), "500");
        assert_eq!(
            (app.left.selected, app.right.selected),
            (left_selected, right_selected)
        );

        state::test_dir::set(None);
        std::fs::remove_dir_all(&config).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_divider_drags_beside_the_editor_without_selecting_text() {
        let (mut app, dir) = editing_beside_a_list("drag_split_editor");
        draw_screen(&mut app);
        let cursor = app.editor.as_ref().unwrap().cursor();
        assert_eq!(app.editor.as_ref().unwrap().selection(), None);
        assert!(!app.list_focus);
        let handle = app.split_handle;
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            handle.x + 1,
            4,
        );
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 30, 4);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 30, 4);
        let terminal = draw_screen(&mut app);
        assert_eq!(app.left_pane_area.width, 30);
        assert_eq!(app.editor_area, app.right_pane_area);
        assert_eq!(app.editor.as_ref().unwrap().cursor(), cursor);
        assert_eq!(app.editor.as_ref().unwrap().selection(), None);
        assert!(!app.list_focus);
        let rows = screen_rows(&terminal);
        assert!(rows.iter().any(|row| row.contains("jeden")), "{rows:#?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn options_equal_panes_puts_the_divider_back_in_the_middle() {
        let (mut app, dir) = editing_beside_a_list("equal_panes");
        assert!(!app.action_enabled(Action::EqualPanes), "greyed when equal");
        app.split = 700;
        assert!(
            app.action_enabled(Action::EqualPanes),
            "with the editor's keyboard too"
        );
        app.run_action(Action::EqualPanes).unwrap();
        assert_eq!(app.split, app::EQUAL_SPLIT);
        assert!(!app.action_enabled(Action::EqualPanes));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every side-by-side view, with either side at its narrowest.
    #[test]
    fn an_unequal_split_draws_every_side_by_side_view() {
        let (mut app, dir) = app_on_a_long_list("split_views");
        let narrow = ui::MIN_SIDE_WIDTH;
        for split in [1, 999] {
            app.split = split;
            let (narrow_side, wide_side) = if split < 500 {
                (app::Side::Left, app::Side::Right)
            } else {
                (app::Side::Right, app::Side::Left)
            };
            // Two listings: the wide one keeps its Date and Time columns.
            let terminal = draw_screen(&mut app);
            let rows = screen_rows(&terminal);
            let (narrow_area, wide_area) = match narrow_side {
                app::Side::Left => (app.left_pane_area, app.right_pane_area),
                app::Side::Right => (app.right_pane_area, app.left_pane_area),
            };
            assert_eq!(narrow_area.width, narrow, "{rows:#?}");
            assert_eq!(wide_area.width, 80 - narrow);
            let wide_headers: Vec<_> = app
                .pane_hits(wide_side)
                .headers
                .iter()
                .map(|&(_, key)| key)
                .collect();
            assert!(wide_headers.contains(&pane::SortKey::Modified), "{rows:#?}");
            let (_, _, text) = pane_row(&app, &terminal, narrow_side, 1);
            assert!(text.contains("f0") || text.contains("sub"), "{text:?}");

            // A listing beside the quick view, either way round.
            app.active = wide_side;
            press(&mut app, KeyCode::F(3));
            assert!(app.quick_view);
            let rows = screen_rows(&draw_screen(&mut app));
            assert!(app.preview_visible_width > 0, "{rows:#?}");
            press(&mut app, KeyCode::F(3));
            app.active = narrow_side;
            press(&mut app, KeyCode::F(3));
            draw_screen(&mut app);
            assert!(app.quick_view);
            press(&mut app, KeyCode::Esc);
            if app.quick_view {
                press(&mut app, KeyCode::F(3));
            }
            assert!(!app.quick_view);

            // The editor beside the listing, on either side.
            for (list_side, editor_width) in [(narrow_side, 80 - narrow), (wide_side, narrow)] {
                app.active = list_side;
                let name = entry_index(app.pane_mut(list_side), "a.txt");
                app.pane_mut(list_side).selected = name;
                app.run_action(Action::Edit).unwrap();
                assert!(app.editor.is_some());
                let terminal = draw_screen(&mut app);
                let rows = screen_rows(&terminal);
                assert_eq!(app.editor_area.width, editor_width, "{rows:#?}");
                let text = app.editor_text_area;
                let first = &terminal.backend().buffer()[(text.x, text.y)];
                assert_eq!(first.symbol(), "x", "{rows:#?}");
                app.run_action(Action::Close).unwrap();
                assert!(app.editor.is_none());
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
