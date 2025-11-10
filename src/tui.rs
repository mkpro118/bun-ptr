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

#[derive(Debug)]
enum TestState {
    Fail(run_tests::Reason),
    Running,
    Success,
}

impl fmt::Display for TestState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TestState::Fail(..) => f.write_str("Fail"),
            TestState::Running => f.write_str("Running"),
            TestState::Success => f.write_str("Success"),
        }
    }
}

#[derive(Debug)]
struct LineState {
    paths: Vec<(ffi::OsString, TestState)>,
}

#[derive(Debug)]
struct TUIRenderer<W: io::Write + fmt::Debug> {
    n_lines: usize,
    n_tests: usize,
    lines: Vec<LineState>,

    writer: W,
    terminal_size: TerminalSize,
}

impl<W: io::Write + fmt::Debug> TUIRenderer<W> {
    pub fn new(
        n_lines: usize,
        n_tests: usize,
        writer: W,
        terminal_size: TerminalSize,
    ) -> Self {
        Self {
            n_lines,
            n_tests,
            writer,
            terminal_size,
            lines: Vec::<LineState>::new(),
        }
    }

    fn render(&mut self) {
        self.reset_cursor();
        self.render_header();
        self.render_lines();
        self.render_footer();
        self.writer.flush();
    }

    fn reset_cursor(&mut self) {
        self.writer.write(b"");
    }

    fn render_header(&mut self) {
        write!(self.writer, "Running {} tests", self.n_tests);
    }

    fn render_lines(&mut self) {
        for (index, line) in self.lines.iter().enumerate() {
            let width = (self.n_lines.ilog10() + 1) as usize;
            write!(self.writer, "# {:>width$} ", index + 1);
        }
    }

    fn render_footer(&self) {}

    fn update_line(
        &mut self,
        line_index: usize,
        state: (&ffi::OsStr, TestState),
    ) {
        self.lines[line_index]
            .paths
            .push((state.0.to_os_string(), state.1));
    }

    fn start_render_loop(&mut self) {
        let interval = time::Duration::from_millis(100);
        while !self.all_tasks_complete() {
            self.render();
            thread::sleep(interval);
        }
    }
    fn all_tasks_complete(&self) -> bool {
        unimplemented!()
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

    // 1 line for header, 1 line for footer, `available = n_rows - 2`
    let available_terminal_rows = run_tests::MAX_THREADS.min(terminal_rows) - 2;

    if (available_terminal_rows as i32) < 0 {
        raw::run_tests_raw(bun_test_flags, paths);
        return;
    }

    let n_lines = available_terminal_rows;

    let paths = paths
        .iter()
        .map(|path| convert::Into::<ffi::OsString>::into(path.as_ref()))
        .collect::<Vec<_>>();

    let n_paths = paths.len();
    let paths = sync::Arc::new(sync::Mutex::new(paths));

    let tui = TUIRenderer::new(n_lines, n_paths, io::stdout(), terminal_size);
    let tui = sync::Arc::new(sync::Mutex::new(tui));

    let bun_test_flags = bun_test_flags
        .iter()
        .map(|x| x.as_ref().to_os_string())
        .collect::<Vec<_>>();
    let bun_test_flags = sync::Arc::new(bun_test_flags);

    let (senders, receiver) =
        mpsc::channel::<(ffi::OsString, run_tests::TestOutput)>();

    let error_handler_thread = std::thread::spawn(move || {
        let mut errors = Vec::<run_tests::TestError>::new();
        for (file, failure) in receiver {
            let (reason, details) = failure.map_or_else(
                |x| handle_process_failure(&x),
                handle_test_failure,
            );

            #[rustfmt::skip]
            errors.push(run_tests::TestError { file, reason, details });
        }
        errors
    });

    let render_tui = tui.clone();
    let render_handler_thread = std::thread::spawn(move || {
        let mut tui = match render_tui.lock() {
            Ok(tui) => tui,
            Err(guard) => {
                render_tui.clear_poison();
                guard.into_inner()
            }
        };
        tui.start_render_loop();
    });

    let mut handles = Vec::<thread::JoinHandle<()>>::with_capacity(n_lines);
    for index in 0..n_lines {
        let flags = bun_test_flags.clone();
        let senders = senders.clone();
        let paths = paths.clone();
        let handle = std::thread::spawn(move || {
            let file = match paths.lock() {
                Ok(mut files) => files.pop(),
                Err(guard) => {
                    paths.clear_poison();
                    guard.into_inner().pop()
                }
            };
            while let Some(ref file) = file {
                let result = run_tests::run_bun_test(&flags, file);

                if result.as_ref().is_ok_and(|output| output.status.success()) {
                    test_ok();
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

    if let Err(err) = render_handler_thread.join() {
        crate::fatal_error!("Failed to stop render thread:\n{err:?}");
        crate::die!();
    }

    run_tests::summarize(&errors);
}

/// Handles the output of a failed test process.
///
/// This function parses the stderr of the process to determine the reason for
/// the failure and to extract detailed error messages.
fn handle_test_failure(output: process::Output) -> (run_tests::Reason, String) {
    use run_tests::Reason::{TestError, TestFailure};
    let process::Output { stderr, .. } = output;
    let test_output = String::from_utf8_lossy(&stderr);

    let has_error = test_output.contains(run_tests::BUN_TEST_ERROR_STRING);

    let reason = if has_error {
        test_error();
        TestError
    } else {
        test_fail();
        TestFailure
    };

    let errors = run_tests::find_errors(&test_output);
    let failures = run_tests::find_failures(&test_output);
    let details = [errors, failures].join("\n").trim().to_owned();

    (reason, details)
}

/// Handles an I/O error that occurred while trying to run a test.
pub fn handle_process_failure(
    err: &std::io::Error,
) -> (run_tests::Reason, String) {
    const MESSAGE: &str =
        "An unexpected error occurred while trying to run the test";
    test_error();

    let message = format!(
        "{MESSAGE}\nOS Error Code: {}\n{}",
        err.raw_os_error()
            .map_or("n/a".to_string(), |x| x.to_string()),
        err.kind(),
    );
    (run_tests::Reason::ProcessError, message)
}

/// Prints an 'E' to stderr to indicate a test error.
#[rustfmt::skip] #[inline] fn test_error() { todo!() }
/// Prints an 'F' to stderr to indicate a test failure.
#[rustfmt::skip] #[inline] fn test_fail() { todo!() }
/// Prints a '.' to stderr to indicate a passing test.
#[rustfmt::skip] #[inline] fn test_ok() { todo!() }
