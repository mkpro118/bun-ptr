#![deny(clippy::allow_attributes)]
#![deny(clippy::complexity)]
#![deny(clippy::correctness)]
#![deny(clippy::expect_used)]
#![deny(clippy::pedantic)]
#![deny(clippy::perf)]
#![deny(clippy::style)]
#![deny(clippy::suspicious)]
#![deny(clippy::unwrap_used)]
#![deny(future_incompatible)]
#![deny(unsafe_code)]

#[cfg(all(feature = "git", feature = "no-git"))]
compile_error!(
    "feature \"git\" and feature \"no-git\" cannot be enabled at the same time"
);

mod collect_files;
mod parse_flags;
mod raw;
mod run_tests;
mod tui;
mod validate_dependencies;

use collect_files::{get_all_test_files, get_files_from_pathspecs};
use parse_flags::{Flags, parse_flags};
use run_tests::run_tests;
use validate_dependencies::validate_dependencies;

#[macro_export]
macro_rules! die {
    () => {
        std::process::exit(1)
    };
}

#[macro_export]
macro_rules! fatal_error {
    ($message:tt) => {
        eprintln!("fatal: {}", format!($message));
    };
}

fn main() {
    if let Err(missing_deps) = validate_dependencies() {
        for missing_dep in &missing_deps {
            fatal_error!("missing dependency {missing_dep:?}");
        }
        die!()
    }

    let args = std::env::args().skip(1);

    let Flags {
        bun_test_flags,
        pathspecs,
    } = match parse_flags(args) {
        Ok(x) => x,
        Err(e) => {
            fatal_error!("{e:?}");
            die!()
        }
    };

    let files = if pathspecs.is_empty() {
        get_all_test_files()
    } else {
        match get_files_from_pathspecs(
            &pathspecs.iter().map(String::as_str).collect::<Vec<_>>(),
        ) {
            Ok(files) => files,
            Err(e) => {
                fatal_error!("failed to collect test files.\nError: {e}");
                die!();
            }
        }
    };

    if files.is_empty() {
        if pathspecs.is_empty() {
            fatal_error!("no test files found");
        } else {
            let mut pathspecs = pathspecs;
            pathspecs.sort_unstable();
            let pathspecs = pathspecs
                .into_iter()
                .map(|p| {
                    if p.starts_with('-') {
                        format!("'{p}' (not a known `bun` flag)")
                    } else {
                        format!("'{p}'")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            fatal_error!(
                "No test files matches the given pathspec {pathspecs}"
            );
        }
        die!();
    }

    run_tests(&bun_test_flags, &files);
}
