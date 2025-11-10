use std::borrow;
use std::ffi;
use std::fmt;
use std::fmt::Write as _;
use std::path;
use std::process;

use crate::raw;
use crate::tui;

/// The maximum number of threads to use for running tests.
pub const MAX_THREADS: usize = 12;

/// A string that indicates an unhandled error in `bun test` output.
pub const BUN_TEST_ERROR_STRING: &str = "# Unhandled error between tests";
/// A string that indicates a failed test in `bun test` output.
pub const BUN_TEST_FAIL_STRING: &str = "(fail)";

/// Represents the reason for a test failure.
#[derive(Debug)]
pub enum Reason {
    /// The test process failed to execute.
    ProcessError,
    /// The test produced an error.
    TestError,
    /// The test failed an assertion.
    TestFailure,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::ProcessError => f.write_str("Process Error"),
            Reason::TestError => f.write_str("Test Errored"),
            Reason::TestFailure => f.write_str("Test Failed"),
        }
    }
}

/// Represents a detailed error for a single test file.
#[derive(Debug)]
pub struct TestError {
    /// The path of the test file that failed.
    pub file: ffi::OsString,
    /// The reason for the failure.
    pub reason: Reason,
    /// Detailed information about the error or failure.
    pub details: String,
}

/// Runs tests on the given files.
///
/// This function will choose between a GUI runner (`run_tests_gui`) and a raw
/// runner (`run_tests_raw`) based on whether the current stdout is a terminal.
///
/// # Arguments
///
/// * `bun_test_flags` - A slice of strings representing flags to be passed to `bun test`.
/// * `paths` - A slice of paths to the test files to be run.
pub fn run_tests<P, S>(bun_test_flags: &[S], paths: &[P])
where
    P: AsRef<path::Path> + fmt::Debug,
    S: AsRef<str> + fmt::Debug,
{
    let bun_test_flags: Vec<ffi::OsString> = bun_test_flags
        .iter()
        .map(|x| ffi::OsString::from(x.as_ref()))
        .collect();

    let runner = if tui::is_stdout_a_tty() {
        tui::run_tests_tui::<P, ffi::OsString>
    } else {
        raw::run_tests_raw::<P, ffi::OsString>
    };

    runner(&bun_test_flags, paths);
}

/// The result of a single test file run.
pub type TestOutput = std::io::Result<process::Output>;
/// Runs `bun test` on a single file.
pub fn run_bun_test(
    bun_test_flag: &[ffi::OsString],
    path: &ffi::OsString,
) -> TestOutput {
    process::Command::new("bun")
        .env("AGENT", "1")
        .env("NO_COLOR", "1")
        .arg("test")
        .args(bun_test_flag)
        .arg(path)
        .output()
}

/// Finds and extracts detailed error messages from `bun test` output.
pub fn find_errors(test_output: &str) -> String {
    let mut lines = test_output.lines().peekable();

    let mut error_delimiter: Option<String> = None;

    let mut error_lines = String::new();

    while let Some(line) = lines.next() {
        let is_error_line = line.contains(BUN_TEST_ERROR_STRING);
        if error_delimiter.is_none() && !is_error_line {
            continue;
        }

        if let Some(ref delimiter) = error_delimiter {
            if line == delimiter {
                error_delimiter = None;
            }
            error_lines.push('\n');
            error_lines.push_str(line);
            continue;
        }

        if !error_lines.is_empty() {
            error_lines.push('\n');
        }
        error_lines.push_str(line);
        error_delimiter = lines.next().map(borrow::ToOwned::to_owned);

        if let Some(ref line) = error_delimiter {
            error_lines.push('\n');
            error_lines.push_str(line);
        }
    }

    error_lines
}

/// Finds and extracts test failure messages from `bun test` output.
pub fn find_failures(test_output: &str) -> String {
    test_output
        .lines()
        .filter_map(|s| {
            let line = s.trim();
            line.starts_with(BUN_TEST_FAIL_STRING)
                .then_some(line.to_owned())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Formats a slice of `TestError` into a single string for display.
fn format_errors(errors: &[TestError]) -> String {
    errors.iter().fold(String::new(), |mut acc, x| {
        let _ = write!(
            &mut acc,
            "File: {} | Reason: {}\nDetails:\n{}\n",
            path::PathBuf::from(x.file.clone()).display(),
            x.reason,
            x.details
        );
        acc
    })
}

/// Prints a summary of the test run, including any errors.
pub fn summarize(errors: &[TestError]) {
    eprintln!();

    if errors.is_empty() {
        return;
    }

    let errors = format_errors(errors);

    let delimiter = "-".repeat(32);
    eprintln!("{delimiter}");
    eprintln!("{errors}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join_lines(lines: &[&str]) -> String {
        lines.join("\n")
    }

    #[test]
    fn test_find_errors() {
        let base_error = join_lines(&[
            "# Unhandled error between tests",
            "-------------------------------",
            "1 | throw new Error(\"err\");",
            "              ^",
            "error: err",
            "      at loadAndEvaluateModule (2:1)",
            "-------------------------------",
        ]);
        let test_data = [
            format!("(fail) test > should fail\n{base_error}"),
            join_lines(&[
                "(fail) test > should fail",
                &base_error,
                "(fail) group > test > should fail",
            ]),
            join_lines(&[
                "(fail) test > should fail",
                "(pass) test > should pass",
                &base_error,
                "(fail) group > test > should fail",
            ]),
            join_lines(&[
                "extraneous",
                "(fail) test > should fail",
                "(pass) test > should pass",
                &base_error,
                "(fail) group > test > should fail",
                "extraneous",
            ]),
        ];

        for inputs in test_data {
            let output = find_errors(&inputs);
            assert_eq!(output, base_error);
        }
    }

    #[test]
    fn test_find_failures() {
        let test_data = [
            [
                "(fail) test > should fail".to_owned(),
                "(fail) test > should fail".to_owned(),
            ],
            [
                join_lines(&[
                    "(fail) test > should fail",
                    "(fail) group > test > should fail",
                ]),
                join_lines(&[
                    "(fail) test > should fail",
                    "(fail) group > test > should fail",
                ]),
            ],
            [
                join_lines(&[
                    "(fail) test > should fail",
                    "(pass) test > should pass",
                    "(fail) group > test > should fail",
                ]),
                join_lines(&[
                    "(fail) test > should fail",
                    "(fail) group > test > should fail",
                ]),
            ],
            [
                join_lines(&[
                    "extraneous",
                    "(fail) test > should fail",
                    "(pass) test > should pass",
                    "(fail) group > test > should fail",
                    "extraneous",
                ]),
                join_lines(&[
                    "(fail) test > should fail",
                    "(fail) group > test > should fail",
                ]),
            ],
        ];

        for [inputs, expected] in test_data {
            let output = find_failures(&inputs);
            assert_eq!(output, expected);
        }
    }

    #[test]
    fn test_format_errors() {
        let errors = vec![
            TestError {
                file: "test1.ts".into(),
                reason: Reason::TestFailure,
                details: "assertion failed".to_string(),
            },
            TestError {
                file: "test2.ts".into(),
                reason: Reason::ProcessError,
                details: "command not found".to_string(),
            },
        ];

        let output = format_errors(&errors);
        let expected = join_lines(&[
            "File: test1.ts | Reason: Test Failed",
            "Details:",
            "assertion failed",
            "File: test2.ts | Reason: Process Error",
            "Details:",
            "command not found",
        ]);
        assert_eq!(output.trim(), expected.trim());
    }
}
