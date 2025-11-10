use std::convert;
use std::ffi;
use std::path;
use std::process;
use std::sync;
use std::sync::mpsc;
use std::thread;

use crate::run_tests;

/// Runs tests in raw mode, without a GUI.
///
/// This function runs tests in parallel using a thread pool and collects the results.
/// It then prints a summary of the test run.
pub fn run_tests_raw<P, S>(bun_test_flags: &[S], paths: &[P])
where
    P: AsRef<path::Path>,
    S: AsRef<ffi::OsStr> + Clone + Send,
{
    let chunk_size = paths.len().div_ceil(run_tests::MAX_THREADS);

    let chunks = paths
        .chunks(chunk_size)
        .map(|c| {
            c.iter()
                .map(|path| convert::Into::<ffi::OsString>::into(path.as_ref()))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();

    let chunks = sync::Arc::new(chunks);

    let bun_test_flags = bun_test_flags
        .iter()
        .map(|x| x.as_ref().to_os_string())
        .collect::<Vec<_>>();
    let bun_test_flags = sync::Arc::new(bun_test_flags);

    let (senders, receiver) =
        mpsc::channel::<(ffi::OsString, run_tests::TestOutput)>();

    let mut handles =
        Vec::<thread::JoinHandle<()>>::with_capacity(run_tests::MAX_THREADS);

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

    eprintln!("Running {} test files", paths.len());

    let n_threads = run_tests::MAX_THREADS.min(chunks.len());
    for index in 0..n_threads {
        let flags = bun_test_flags.clone();
        let senders = senders.clone();
        let chunks = chunks.clone();
        let handle = std::thread::spawn(move || {
            for file in &chunks[index] {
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

    run_tests::summarize(&errors);
}

/// Handles the output of a failed test process.
///
/// This function parses the stderr of the process to determine the reason for
/// the failure and to extract detailed error messages.
pub(crate) fn handle_test_failure(
    output: process::Output,
) -> (run_tests::Reason, String) {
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
#[rustfmt::skip] #[inline] pub(crate) fn test_error() { eprint!("E"); }
/// Prints an 'F' to stderr to indicate a test failure.
#[rustfmt::skip] #[inline] pub(crate) fn test_fail() { eprint!("F"); }
/// Prints a '.' to stderr to indicate a passing test.
#[rustfmt::skip] #[inline] pub(crate) fn test_ok() { eprint!("."); }

#[cfg(test)]
mod tests {
    use super::*;

    #[inline]
    fn join_lines(lines: &[&str]) -> String {
        lines.join("\n")
    }

    #[test]
    fn test_handle_process_failure() {
        let io_error = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "command not found",
        );
        let (reason, details) = handle_process_failure(&io_error);

        assert!(matches!(reason, run_tests::Reason::ProcessError));

        assert!(details.contains(
            "An unexpected error occurred while trying to run the test"
        ));
        assert!(details.contains("n/a")); // OS Error code
        assert!(details.contains(&format!("{}", io_error.kind())));
    }

    #[test]
    #[cfg(unix)]
    fn test_handle_test_failure_error() {
        use std::os::unix::process::ExitStatusExt;

        let base_error = join_lines(&[
            "# Unhandled error between tests",
            "-------------------------------",
            "1 | throw new Error(\"err\");",
            "              ^",
            "error: err",
            "      at loadAndEvaluateModule (2:1)",
            "-------------------------------",
        ]);
        let stderr = join_lines(&["(fail) test > should fail", &base_error]);

        let output = process::Output {
            status: process::ExitStatus::from_raw(1),
            stdout: vec![],
            stderr: stderr.into_bytes(),
        };

        let (reason, details) = handle_test_failure(output);
        assert!(matches!(reason, run_tests::Reason::TestError));

        let expected_details =
            join_lines(&[&base_error, "(fail) test > should fail"]);
        assert_eq!(details, expected_details);
    }

    #[test]
    #[cfg(unix)]
    fn test_handle_test_failure_fail() {
        use std::os::unix::process::ExitStatusExt;

        let output = process::Output {
            status: process::ExitStatus::from_raw(1),
            stdout: vec![],
            stderr: b"(fail) test > should fail".to_vec(),
        };

        let (reason, details) = handle_test_failure(output);
        assert!(matches!(reason, run_tests::Reason::TestFailure));

        let expected_details = "(fail) test > should fail";
        assert_eq!(details, expected_details);
    }
}
