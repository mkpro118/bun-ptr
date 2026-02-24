//! This module is responsible for finding and collecting test files from the
//! filesystem.
//!
//! It provides functionality for walking directory trees, respecting ignore
//! patterns, and identifying test files. The main entry point is the
//! `get_files_from_pathspecs` function.
//!
//! ## Configuration
//!
//! The behavior of this module can be configured via environment variables and
//! feature flags.
//!
//! ### Environment Variables
//!
//! - `BPTR_FILE_PATTERNS`: A comma or colon-separated list of substrings used
//!   to identify test files (e.g., `.test.ts,_spec.js`). This overrides the
//!   default patterns.
//! - `BPTR_IGNORE_DIRS`: A comma or colon-separated list of directory names to
//!   add to the default ignore list.
//! - `BPTR_NO_IGNORE_DIRS`: A comma or colon-separated list of directory names
//!   to remove from the default ignore list, allowing traversal into
//!   directories that would normally be skipped.
//!
//! ### Feature Flags
//!
//! - `git`: When enabled, the module uses `git ls-files` for fast,
//!   repository-aware file discovery (this is the default). Without this
//!   feature, it falls back to a manual directory walk.

use std::collections::{HashSet, VecDeque};
use std::fs::DirEntry;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const COLON: char = ':';
const COMMA: char = ',';
const PERIOD: char = '.';

const CURRENT_WORKING_DIRECTORY_STRING: &str = ".";
const IGNORE_DIRS_ENV_VAR: &str = "BPTR_IGNORE_DIRS";
const NO_IGNORE_DIRS_ENV_VAR: &str = "BPTR_NO_IGNORE_DIRS";

/// A list of directory and file names that are commonly ignored in Node.js
/// projects.
/// This list was taken from the github's Node.gitignore template
/// See: <https://github.com/github/gitignore/blob/fc6ce5da28a8c3480cc8a5acad050449f72a9261/Node.gitignore>
// This layout was made with git-column[1]
#[rustfmt::skip]
pub const DEFAULT_SKIP_NAMES: [&str; 35] = [
    ".cache",        ".node_repl_history", ".temp",            "dist",
    ".docusaurus",   ".npm",               ".vite",            "jspm_packages",
    ".dynamodb",     ".nuxt",              ".vitepress",       "lib-cov",
    ".eslintcache",  ".nyc_output",        ".vscode-test",     "logs",
    ".firebase",     ".output",            ".vuepress",        "node_modules",
    ".fusebox",      ".parcel-cache",      ".yarn",            "out",
    ".grunt",        ".serverless",        "bower_components", "pids",
    ".lock-wscript", ".stylelintcache",    "build",            "web_modules",
    ".next",         ".svelte-kit",        "coverage",
];

/// Default patterns used to identify test files if the `BPTR_FILE_PATTERNS`
/// environment variable is not set.
const DEFAULT_FILE_PATTERNS: [&str; 4] = [".test", ".spec", "_test", "_spec"];

/// Set of patterns used to identify test files.
static FILE_PATTERNS: OnceLock<HashSet<String>> = OnceLock::new();
/// Set of file and directory names to ignore during traversal.
static IGNORE_SET: OnceLock<HashSet<String>> = OnceLock::new();

/// A helper macro to lazily initialize and retrieve the global `IGNORE_SET`.
macro_rules! get_ignore_set {
    () => {
        IGNORE_SET.get_or_init(build_ignore_set_from_env)
    };
}

/// A macro to finalize the collected file paths.
///
/// It strips the current working directory prefix from the paths and filters
/// them one last time to ensure they are valid test files.
macro_rules! finalize_paths {
    ($cwd:ident, $path_list:expr) => {
        $path_list
            .into_iter()
            .map(|p| p.strip_prefix(&$cwd).unwrap_or(&p).to_path_buf())
            .filter(|x| is_test_file(x))
            .collect()
    };
}

/// A directory walker that iterates over files and directories, respecting a
/// set of ignore patterns.
///
/// This iterator performs a depth-first traversal and skips directories that
/// match the patterns in the global `IGNORE_SET`.
pub struct WalkDirIter {
    /// A deque of directory handles to process.
    deque: VecDeque<std::fs::ReadDir>,
}

impl WalkDirIter {
    /// Creates a new `WalkDirIter` starting at the given `root` path.
    ///
    /// This also triggers the initialization of the global `IGNORE_SET` if it
    /// hasn't been already.
    pub fn new(root: &Path) -> std::io::Result<Self> {
        let _ = get_ignore_set!();
        Ok(Self {
            deque: VecDeque::from([std::fs::read_dir(root)?]),
        })
    }

    /// Fetches the next `DirEntry` from the current directory being traversed.
    ///
    /// If the current directory is exhausted, it pops it from the deque and
    /// proceeds to the next one. Returns `None` when traversal is complete.
    fn fetch_next_entry(&mut self) -> Option<std::io::Result<DirEntry>> {
        loop {
            if let Some(res) = self.deque.back_mut()?.next() {
                return Some(res);
            }
            self.deque.pop_back();
        }
    }
}

impl Iterator for WalkDirIter {
    type Item = std::io::Result<PathBuf>;

    /// Advances the iterator and returns the next file path.
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            // Fetch an entry or finish
            let entry = match self.fetch_next_entry()? {
                Ok(e) => e,
                Err(e) => return Some(Err(e)),
            };

            // Name-based filtering
            if should_skip(&entry.file_name()) {
                continue;
            }

            // Branch on file type (use file_type() to avoid extra stat)
            let ft = match entry.file_type() {
                Ok(ft) => ft,
                Err(e) => return Some(Err(e)),
            };

            if ft.is_dir() {
                match std::fs::read_dir(entry.path()) {
                    Ok(child) => self.deque.push_back(child),
                    Err(e) => return Some(Err(e)),
                }
                continue;
            }

            if ft.is_file() {
                return Some(Ok(entry.path()));
            }
        }
    }
}

/// A module for finding files using `git ls-files`.
/// This is enabled with the `git` feature flag.
#[cfg(feature = "git")]
mod get_files {
    use std::process::{Command, Output, Stdio};

    use super::{PathBuf, get_all_test_files, is_test_file};

    const CARRIAGE_RETURN: &[u8] = b"\r";
    const NEWLINE_BYTE: u8 = b'\n';

    const GIT: &str = "git";
    const LS_FILES: &str = "ls-files";
    const PATHSPEC_SEPARATOR: &str = "--";

    pub fn get_files_from_pathspecs(
        pathspecs: &[&str],
    ) -> Result<Vec<PathBuf>, std::io::Error> {
        let cwd = std::env::current_dir()?;

        let mut collected = Vec::<PathBuf>::new();
        let mut files_matching_pathspec =
            ls_files_with_pathspec(pathspecs)?.into_iter().peekable();

        // If the primary search (git ls-files or fnmatch) finds files, use
        // them.
        if files_matching_pathspec.peek().is_some() {
            collected.extend(files_matching_pathspec);
        }

        // Otherwise, fall back to a substring search over all test files in the
        // repo.
        if !collected.is_empty() {
            return Ok(finalize_paths!(cwd, collected));
        }

        let collected = get_all_test_files();
        let collected = collected.into_iter().filter_map(|file| {
            pathspecs
                .iter()
                .any(|pathspec| file.to_string_lossy().contains(pathspec))
                .then_some(file)
        });

        Ok(finalize_paths!(cwd, collected))
    }

    /// Executes `git ls-files` with a given pathspec to find matching files.
    fn ls_files_with_pathspec(
        pathspecs: &[&str],
    ) -> Result<Vec<PathBuf>, std::io::Error> {
        let Output {
            status,
            stdout,
            stderr,
        } = Command::new(GIT)
            .stdin(Stdio::null()) // we will not send any input
            .arg(LS_FILES)
            .arg(PATHSPEC_SEPARATOR) // pathspec separator
            .args(pathspecs)
            .output()?;

        if !status.success() {
            let pathspec = pathspecs.join(" ");
            return Err(std::io::Error::other(format!(
                "Unexpected error occured: \
                `{GIT} {LS_FILES} {PATHSPEC_SEPARATOR} {pathspec}` exited \
                 with {status}\nstdout: {}\nstderr: {}\n",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            )));
        }

        Ok(stdout
            .split(|&byte| byte == NEWLINE_BYTE)
            .map(|line| line.strip_suffix(CARRIAGE_RETURN).unwrap_or(line))
            .map(|line| (line, String::from_utf8(line.to_vec())))
            .filter_map(|(original_line, try_line_as_str)| match try_line_as_str {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!(
                        "Skipping file \"{}\" because it is not a valid path\n\
                        Error: {}",
                        String::from_utf8_lossy(original_line),
                        e,
                        );
                    None
                }
            })
            .map(PathBuf::from)
            .collect())
    }
}

/// A module for finding files using `fnmatch` as a fallback.
/// This is used when the `git` feature flag is not enabled.
#[cfg(not(feature = "git"))]
mod get_files {
    use fnmatch::fnmatch;

    use super::*;

    pub fn get_files_from_pathspecs(
        pathspecs: &[&str],
    ) -> Result<Vec<PathBuf>, std::io::Error> {
        println!("usingt fnmathc git");
        let cwd = std::env::current_dir()?;

        pathspecs
            .iter()
            .try_fold(
                (Vec::<PathBuf>::new(), Vec::<PathBuf>::new()),
                |(mut collected, mut cache), pathspec| {
                    let matched_files = fnmatch(pathspec);
                    let mut file_paths = match matched_files {
                        Ok(fp) => fp.into_iter().map(PathBuf::from).peekable(),
                        Err(e) => {
                            return Err(std::io::Error::other(e.to_string()));
                        }
                    };

                    // If the primary search (git ls-files or fnmatch) finds files, use
                    // them.
                    if file_paths.peek().is_some() {
                        collected.extend(file_paths);
                    }

                    // Otherwise, fall back to a substring search over all test files in the
                    // repo.
                    if cache.is_empty() {
                        cache = get_all_test_files();
                    }

                    collected.extend(cache.iter().filter_map(|file| {
                        file.to_string_lossy()
                            .contains(pathspec)
                            .then_some(file.to_owned())
                    }));

                    Ok((collected, cache))
                },
            )
            .map(|(collected, _)| finalize_paths!(cwd, collected))
    }
}

/// Finds and collects test files based on a series of pathspecs.
///
/// This function serves as the main public API of the module. It
/// intelligently searches for files based on the provided pathspecs.
///
/// ## Search Logic
/// For each pathspec, it first attempts a primary search strategy:
/// - If the `git` feature is enabled, it uses `git ls-files <pathspec>`.
/// - Otherwise, it uses `fnmatch` to match glob patterns.
///
/// If the primary search for a pathspec yields no results, it falls back
/// to a simple substring search over all test files found in the entire
/// project (discovered by `get_all_test_files`).
///
/// ## Examples
///
/// ```no_run
/// // Example: find all test files in the `src/api` directory
/// let pathspecs = vec!["src/api"];
/// let files = bun_ptr::collect_files::get_files_from_pathspecs(pathspecs.into_iter());
/// ```
pub use get_files::get_files_from_pathspecs;

/// Walks from the current directory (`.`) and collects all files whose **file
/// name** contains any substring in `BPTR_FILE_PATTERNS` (or the defaults).
///
/// This function is used as a fallback mechanism by `get_files_from_pathspecs`
/// when a primary search yields no results.
///
/// Errors during traversal are skipped; only successfully discovered files are
/// returned.
pub fn get_all_test_files() -> Vec<PathBuf> {
    WalkDirIter::new(Path::new(CURRENT_WORKING_DIRECTORY_STRING))
        .map(|iter| {
            iter.filter_map(Result::ok)
                .filter(|path| is_test_file(path))
                .collect()
        })
        .unwrap_or_default()
}

/// Checks if a given path should be considered a test file.
///
/// A file is considered a test file if its name contains any of the substrings
/// defined in the `FILE_PATTERNS` set.
#[inline]
fn is_test_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| {
            file_patterns()
                .iter()
                .any(|p| is_js_or_ts_file(name) && name.contains(p))
        })
}

/// Checks if a given path has a JavaScript or TypeScript file extension
///
/// A file is considered a JS/TS file if its file extension is one of `'.js'`,
/// `'.ts'`, `'.jsx'`, or `'.tsx'`
#[inline]
fn is_js_or_ts_file(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("ts")
            || ext.eq_ignore_ascii_case("js")
            || ext.eq_ignore_ascii_case("tsx")
            || ext.eq_ignore_ascii_case("jsx")
    })
}

/// Lazily initializes and returns the set of test file patterns.
///
/// It first checks for the `BPTR_FILE_PATTERNS` environment variable. If
/// present, it parses it to create the set. Otherwise, it falls back to
/// `DEFAULT_FILE_PATTERNS`.
fn file_patterns() -> &'static HashSet<String> {
    FILE_PATTERNS.get_or_init(|| match std::env::var("BPTR_FILE_PATTERNS") {
        Ok(val) => val
            .split([COMMA, COLON])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<HashSet<_>>(),
        Err(_) => DEFAULT_FILE_PATTERNS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    })
}

/// Checks if a given file or directory name should be skipped during traversal.
///
/// A name is skipped if it starts with a `.` or if it is present in the global
/// `IGNORE_SET`.
#[inline]
fn should_skip(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|s| s.starts_with(PERIOD) || get_ignore_set!().contains(s))
}

/// Builds the set of ignored names from defaults and environment variables.
///
/// It combines `DEFAULT_SKIP_NAMES` with names from `BPTR_IGNORE_DIRS`,
/// and then removes any names specified in `BPTR_NO_IGNORE_DIRS`.
fn build_ignore_set_from_env() -> HashSet<String> {
    std::iter::once_with(|| parse_env_list(NO_IGNORE_DIRS_ENV_VAR))
        .map(|removals| {
            DEFAULT_SKIP_NAMES
                .iter()
                .map(|&s| s.to_owned())
                .chain(parse_env_list(IGNORE_DIRS_ENV_VAR))
                .filter(|name| !removals.contains(name))
                .collect()
        })
        .next()
        .unwrap_or_default()
}

/// Parses a comma or colon-separated list of strings from an environment
/// variable.
///
/// Returns a `HashSet` of the parsed, trimmed, and non-empty strings.
fn parse_env_list(env_var: &str) -> HashSet<String> {
    std::env::var(env_var)
        .map(|val| {
            val.split([COMMA, COLON])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}
