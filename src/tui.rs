#![allow(unsafe_code, dead_code)]

//! This is the output format. it has a header, lines and footer.
//! on the lines, we will truncate the file name to fit the terminal size
//!
//!
//! Running X tests across N threads
//! #1: (X/Y) | 00:12 | filePath1
//! #2: (X/Y) | 00:10 | filePath2
//! #3: (X/Y) | 00:00 | filePath3
//! #4: (X/Y) | 00:25 | filePath4
//! #5: (X/Y) | 00:03 | filePath5
//! #6: (X/Y) | 00:12 | filePath6
//! #7: (X/Y) | 00:05 | filePath7
//! ✓ X  ✗ Y  Z%

use std::borrow::Cow;
use std::convert;
use std::ffi;
use std::fmt;
use std::io;
use std::path;
use std::process;
use std::sync;
use std::sync::mpsc;
use std::thread;
use std::time;

use crate::raw;
use crate::run_tests;

/// The minimum terminal width to display filenames.
const MIN_WIDTH_FOR_FILENAME: u16 = 48;

/// The width of the progress bar itself (excluding brackets).
const PROGRESS_BAR_WIDTH: usize = 20;
/// Spinner frames for the worker animation.
const SPINNER_FRAMES: [char; 4] = ['|', '/', '-', '\\'];

/// ANSI escape codes for terminal control.
mod ansi {
    /// Clears the current line.
    pub const CLEAR_LINE: &str = "\x1b[2K";

    /// Resets all text attributes.
    pub const RESET: &str = "\x1b[0m";

    /// Sets text color to green.
    pub const GREEN: &str = "\x1b[32m";

    /// Sets text color to red.
    pub const RED: &str = "\x1b[31m";

    /// Hides the cursor.
    pub const HIDE_CURSOR: &str = "\x1b[?25l";

    /// Shows the cursor.
    pub const SHOW_CURSOR: &str = "\x1b[?25h";

    /// Moves cursor to the beginning of the line.
    #[expect(dead_code)]
    pub const MOVE_TO_LINE_START: &str = "\r";
}

/// Terminal size in (rows, columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    rows: u16,
    cols: u16,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self { rows: 24, cols: 80 }
    }
}

#[cfg(unix)]
mod unix_terminal {
    use super::*;

    use std::os::unix::io::RawFd;

    #[repr(C)]
    struct Winsize {
        row: u16,
        col: u16,
        xpixel: u16,
        ypixel: u16,
    }

    const TIOCGWINSZ: u64 = 0x5413;
    const STDERR_FD: RawFd = 2;
    const STDOUT_FD: RawFd = 1;

    unsafe extern "C" {
        fn ioctl(fd: RawFd, request: u64, ...) -> i32;
        fn isatty(fd: RawFd) -> i32;
    }

    /// Checks if stdout is a terminal using isatty FFI.
    pub fn is_stdout_a_tty() -> bool {
        unsafe { isatty(STDOUT_FD) != 0 }
    }

    pub fn get_terminal_size() -> Option<TerminalSize> {
        let mut size: Winsize = Winsize {
            row: 0,
            col: 0,
            xpixel: 0,
            ypixel: 0,
        };

        let result = unsafe { ioctl(STDERR_FD, TIOCGWINSZ, &raw mut size) };

        (result == 0 && size.row > 0 && size.col > 0).then_some(TerminalSize {
            rows: size.row,
            cols: size.col,
        })
    }
}

#[cfg(windows)]
mod windows_terminal {
    use std::mem;

    #[repr(C)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct SmallRect {
        left: i16,
        top: i16,
        right: i16,
        bottom: i16,
    }

    #[repr(C)]
    struct ConsoleScreenBufferInfo {
        size: Coord,
        cursor_position: Coord,
        attributes: u16,
        window: SmallRect,
        maximum_window_size: Coord,
    }

    type Handle = *mut std::ffi::c_void;
    const STD_ERROR_HANDLE: i32 = -11;
    const FILE_TYPE_CHAR: u32 = 0x0002;
    const INVALID_HANDLE_VALUE: Handle = usize::MAX as Handle;
    const STD_OUTPUT_HANDLE: i32 = -11;

    unsafe extern "system" {
        fn GetFileType(hfile: Handle) -> u32;
        fn GetConsoleScreenBufferInfo(
            hconsoleoutput: Handle,
            lpconsolescreenbufferinfo: *mut ConsoleScreenBufferInfo,
        ) -> i32;
        fn GetStdHandle(nstdhandle: u32) -> Handle;
    }

    /// Checks if stdout is a terminal using Windows API.
    pub fn is_stdout_a_tty() -> bool {
        let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE as u32) };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return false;
        }

        let file_type = unsafe { GetFileType(handle) };
        file_type == FILE_TYPE_CHAR
    }

    pub fn get_terminal_size() -> Option<TerminalSize> {
        let handle = unsafe { GetStdHandle(STD_ERROR_HANDLE as u32) };
        if handle.is_null() {
            return None;
        }

        let mut info: ConsoleScreenBufferInfo = unsafe { mem::zeroed() };
        let result = unsafe { GetConsoleScreenBufferInfo(handle, &mut info) };

        if result != 0 {
            let width = info.window.right - info.window.left + 1;
            let height = info.window.bottom - info.window.top + 1;

            if width > 0 && height > 0 {
                return Some(TerminalSize {
                    rows: height as u16,
                    cols: width as u16,
                });
            }
        }

        None
    }
}

#[cfg(unix)]
pub use unix_terminal::*;

#[cfg(windows)]
pub use windows_terminal::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TestState {
    Done,
    Fail,
    Idle,
    Running,
    Success,
}

impl fmt::Display for TestState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TestState::Done => f.write_str("Done"),
            TestState::Fail => f.write_str("Fail"),
            TestState::Idle => f.write_str("Idle"),
            TestState::Running => f.write_str("Running"),
            TestState::Success => f.write_str("Success"),
        }
    }
}

#[derive(Debug, Clone)]
struct LineState {
    completed: usize,
    current_path: Option<ffi::OsString>,
    elapsed: time::Duration,
    started_at: Option<time::Instant>,
    state: TestState,
}

impl Default for LineState {
    fn default() -> Self {
        Self {
            completed: 0,
            current_path: None,
            elapsed: time::Duration::from_secs(0),
            started_at: None,
            state: TestState::Idle,
        }
    }
}

impl LineState {
    fn duration_for_display(&self) -> time::Duration {
        match self.started_at {
            Some(start) => self.elapsed + start.elapsed(),
            None => self.elapsed,
        }
    }
}

#[derive(Debug)]
struct TUIRenderer<W: io::Write + fmt::Debug> {
    completed: usize,
    failures: usize,
    frame_index: usize,
    has_rendered: bool,
    lines: Vec<LineState>,
    n_lines: usize,
    n_tests: usize,
    successes: usize,
    terminal_size: TerminalSize,
    writer: W,
    cursor_hidden: bool,
}

impl<W: io::Write + fmt::Debug> TUIRenderer<W> {
    pub fn new(
        n_lines: usize,
        n_tests: usize,
        writer: W,
        terminal_size: TerminalSize,
    ) -> Self {
        Self {
            completed: 0,
            failures: 0,
            frame_index: 0,
            has_rendered: false,
            lines: vec![LineState::default(); n_lines],
            n_lines,
            n_tests,
            successes: 0,
            terminal_size,
            writer,
            cursor_hidden: false,
        }
    }

    fn render_once(&mut self) -> bool {
        self.ensure_cursor_hidden();
        self.reset_cursor();
        self.render_header();
        self.render_lines();
        self.render_footer();
        let _ = self.writer.flush();
        self.frame_index = self.frame_index.wrapping_add(1);
        self.all_tasks_complete()
    }

    fn finalize(&mut self) {
        if self.cursor_hidden {
            let _ = write!(self.writer, "{}", ansi::SHOW_CURSOR);
            self.cursor_hidden = false;
        }
        let _ = self.writer.flush();
    }

    fn ensure_cursor_hidden(&mut self) {
        if !self.cursor_hidden {
            let _ = write!(self.writer, "{}", ansi::HIDE_CURSOR);
            self.cursor_hidden = true;
        }
    }

    fn reset_cursor(&mut self) {
        if !self.has_rendered {
            self.has_rendered = true;
            return;
        }
        let total_lines = self.total_lines();
        let _ = write!(self.writer, "\x1b[{total_lines}F");
    }

    fn render_header(&mut self) {
        let message = format!(
            "Running {} test files across {} threads",
            self.n_tests, self.n_lines
        );
        self.write_line(&message);
    }

    fn render_lines(&mut self) {
        if self.lines.is_empty() {
            self.write_line("No active workers");
            return;
        }

        let width = self.index_width();

        for index in 0..self.lines.len() {
            let line_message = {
                let line = &self.lines[index];
                let duration =
                    Self::format_duration(line.duration_for_display());
                let activity = self.activity_symbol(line.state);
                let prefix = format!(
                    "{activity} #{:>width$}: ({}/{}) | {} | {:<7} | ",
                    index + 1,
                    line.completed,
                    self.n_tests,
                    duration,
                    line.state,
                    width = width
                );

                let prefix_columns = prefix.chars().count();
                let path_segment = match line.current_path.as_ref() {
                    Some(path) => self.truncate_path(path, prefix_columns),
                    None => "-".to_string(),
                };

                format!("{prefix}{path_segment}")
            };
            self.write_line(&line_message);
        }
    }

    fn render_footer(&mut self) {
        let progress = self.progress_ratio();

        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            clippy::cast_sign_loss
        )]
        let filled = ((progress * PROGRESS_BAR_WIDTH as f64).round() as usize)
            .min(PROGRESS_BAR_WIDTH);

        let bar = format!(
            "[{}{}]",
            "=".repeat(filled),
            " ".repeat(PROGRESS_BAR_WIDTH - filled)
        );

        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let percent = (progress * 100.0).round() as u8;
        let summary = format!(
            "{bar} + {}  - {}  {percent:>3}%",
            self.successes, self.failures
        );
        self.write_line(&summary);
    }

    fn update_line(
        &mut self,
        line_index: usize,
        path: Option<&ffi::OsStr>,
        state: TestState,
    ) {
        if let Some(line) = self.lines.get_mut(line_index) {
            match state {
                TestState::Running => {
                    line.state = TestState::Running;
                    line.current_path = path.map(ffi::OsStr::to_os_string);
                    if line.started_at.is_none() {
                        line.started_at = Some(time::Instant::now());
                    }
                }
                TestState::Success | TestState::Fail => {
                    line.state = state;
                    if let Some(path) = path {
                        line.current_path = Some(path.to_os_string());
                    }
                    line.completed = line.completed.saturating_add(1);
                    self.completed = self.completed.saturating_add(1);
                    match state {
                        TestState::Success => {
                            self.successes = self.successes.saturating_add(1);
                        }
                        TestState::Fail => {
                            self.failures = self.failures.saturating_add(1);
                        }
                        _ => {}
                    }
                }
                TestState::Done => {
                    line.state = TestState::Done;
                    line.current_path = None;
                    if let Some(start) = line.started_at.take() {
                        line.elapsed += start.elapsed();
                    }
                }
                TestState::Idle => {
                    line.state = TestState::Idle;
                    line.current_path = None;
                }
            }
        }
    }

    fn truncate_path(
        &self,
        path: &ffi::OsStr,
        prefix_columns: usize,
    ) -> String {
        if self.terminal_size.cols < MIN_WIDTH_FOR_FILENAME {
            return String::new();
        }

        let total_cols = usize::from(self.terminal_size.cols);
        if total_cols <= prefix_columns {
            return String::new();
        }

        let max_width = total_cols - prefix_columns;
        if max_width == 0 {
            return String::new();
        }

        let display = path.to_string_lossy().into_owned();
        let chars: Vec<char> = display.chars().collect();
        if chars.len() <= max_width {
            return display;
        }

        if max_width <= 3 {
            return chars[chars.len() - max_width..].iter().collect();
        }

        let mut output = String::from("...");
        output.extend(chars[chars.len() - (max_width - 3)..].iter());
        output
    }

    fn write_line(&mut self, content: &str) {
        let clipped = self.clip_to_terminal(content);
        let _ = writeln!(self.writer, "{}{}", ansi::CLEAR_LINE, clipped);
    }

    fn format_duration(duration: time::Duration) -> String {
        let total_seconds = duration.as_secs();
        let minutes = total_seconds / 60;
        let seconds = total_seconds % 60;
        format!("{minutes:02}:{seconds:02}")
    }

    #[expect(clippy::cast_precision_loss)]
    fn progress_ratio(&self) -> f64 {
        if self.n_tests == 0 {
            1.0
        } else {
            let completed = self.completed.min(self.n_tests);
            completed as f64 / self.n_tests as f64
        }
    }

    fn index_width(&self) -> usize {
        let count = self.lines.len();
        if count <= 1 { 1 } else { (count.ilog10() + 1) as usize }
    }

    fn total_lines(&self) -> usize {
        // Header + footer + worker lines
        2 + self.lines.len()
    }

    fn all_tasks_complete(&self) -> bool {
        self.completed >= self.n_tests
    }

    fn clip_to_terminal<'a>(&self, content: &'a str) -> Cow<'a, str> {
        let max_cols = usize::from(self.terminal_size.cols);
        if max_cols == 0 {
            return Cow::Borrowed("");
        }
        for (columns, (idx, ..)) in content.char_indices().enumerate() {
            if columns == max_cols {
                return Cow::Owned(content[..idx].to_string());
            }
        }
        Cow::Borrowed(content)
    }

    fn activity_symbol(&self, state: TestState) -> char {
        match state {
            TestState::Running => self.spinner_symbol(),
            TestState::Done => '=',
            TestState::Success => '+',
            TestState::Fail => '-',
            TestState::Idle => '.',
        }
    }

    fn spinner_symbol(&self) -> char {
        let index = self.frame_index % SPINNER_FRAMES.len();
        SPINNER_FRAMES[index]
    }
}

/// Runs tests in raw mode, without a GUI.
///
/// This function runs tests in parallel using a thread pool and collects the results.
/// It then prints a summary of the test run.
pub fn run_tests_tui<P, S>(bun_test_flags: &[S], paths: &[P])
where
    P: AsRef<path::Path>,
    S: AsRef<ffi::OsStr> + Clone + Send,
{
    let terminal_size = get_terminal_size().unwrap_or_default();
    let terminal_rows: usize = terminal_size.rows.into();

    // 1 line for header, 1 line for footer
    let usable_rows = terminal_rows.saturating_sub(2);
    if usable_rows == 0 {
        raw::run_tests_raw(bun_test_flags, paths);
        return;
    }

    let collected_paths = paths
        .iter()
        .map(|path| convert::Into::<ffi::OsString>::into(path.as_ref()))
        .collect::<Vec<_>>();

    let n_paths = collected_paths.len();
    let n_lines = usable_rows
        .min(run_tests::MAX_THREADS)
        .min(std::cmp::max(n_paths, 1));
    let paths = sync::Arc::new(sync::Mutex::new(collected_paths));

    let tui = TUIRenderer::new(n_lines, n_paths, io::stdout(), terminal_size);
    let tui = sync::Arc::new(sync::Mutex::new(tui));

    let bun_test_flags = bun_test_flags
        .iter()
        .map(|x| x.as_ref().to_os_string())
        .collect::<Vec<_>>();
    let bun_test_flags = sync::Arc::new(bun_test_flags);

    let (senders, receiver) =
        mpsc::channel::<(ffi::OsString, run_tests::TestOutput)>();

    let error_handler_thread = thread::spawn(move || {
        let mut errors = Vec::<run_tests::TestError>::new();
        for (file, failure) in receiver {
            let (reason, details) = failure.map_or_else(
                |err| handle_process_failure(&err),
                handle_test_failure,
            );

            #[rustfmt::skip]
            errors.push(run_tests::TestError { file, reason, details });
        }
        errors
    });

    let mut handles = Vec::<thread::JoinHandle<()>>::with_capacity(n_lines);
    for index in 0..n_lines {
        let flags = bun_test_flags.clone();
        let senders = senders.clone();
        let paths = paths.clone();
        let tui = tui.clone();
        let handle = thread::spawn(move || {
            loop {
                let file = {
                    let mut files = lock_mutex(paths.as_ref());
                    files.pop()
                };

                let Some(file) = file else {
                    let mut renderer = lock_mutex(tui.as_ref());
                    renderer.update_line(index, None, TestState::Done);
                    break;
                };

                {
                    let mut renderer = lock_mutex(tui.as_ref());
                    renderer.update_line(
                        index,
                        Some(file.as_os_str()),
                        TestState::Running,
                    );
                }

                let result = run_tests::run_bun_test(&flags, &file);

                let status_success =
                    result.as_ref().is_ok_and(|output| output.status.success());

                let new_state = if status_success {
                    TestState::Success
                } else {
                    TestState::Fail
                };
                {
                    let mut renderer = lock_mutex(tui.as_ref());
                    renderer.update_line(
                        index,
                        Some(file.as_os_str()),
                        new_state,
                    );
                }

                if status_success {
                    continue;
                }

                if let Err(err) = senders.send((file.clone(), result)) {
                    crate::fatal_error!("Failed to send test error:\n{err}");
                    crate::die!();
                }
            }
        });
        handles.push(handle);
    }

    let render_interval = time::Duration::from_millis(100);
    loop {
        let mut renderer = lock_mutex(tui.as_ref());
        let done = renderer.render_once();
        if done {
            renderer.finalize();
            break;
        }
        drop(renderer);
        thread::sleep(render_interval);
    }

    for handle in handles {
        if let Err(err) = handle.join() {
            crate::fatal_error!("Failed to send test error:\n{err:?}");
            crate::die!();
        }
    }

    drop(senders);

    let errors = match error_handler_thread.join() {
        Ok(errors) => errors,
        Err(err) => {
            crate::fatal_error!("Failed to gather test results:\n{err:?}");
            crate::die!();
        }
    };

    run_tests::summarize(&errors);
}

fn lock_mutex<T>(mutex: &sync::Mutex<T>) -> sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            mutex.clear_poison();
            poisoned.into_inner()
        }
    }
}

fn handle_test_failure(output: process::Output) -> (run_tests::Reason, String) {
    use run_tests::Reason::{TestError, TestFailure};
    let process::Output { stderr, .. } = output;
    let test_output = String::from_utf8_lossy(&stderr);

    let has_error = test_output.contains(run_tests::BUN_TEST_ERROR_STRING);
    let reason = if has_error { TestError } else { TestFailure };

    let errors = run_tests::find_errors(&test_output);
    let failures = run_tests::find_failures(&test_output);
    let details = [errors, failures]
        .into_iter()
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    (reason, details)
}

fn handle_process_failure(err: &io::Error) -> (run_tests::Reason, String) {
    const MESSAGE: &str =
        "An unexpected error occurred while trying to run the test";

    let message = format!(
        "{MESSAGE}\nOS Error Code: {}\n{}",
        err.raw_os_error()
            .map_or_else(|| "n/a".to_string(), |x| x.to_string()),
        err.kind(),
    );
    (run_tests::Reason::ProcessError, message)
}
