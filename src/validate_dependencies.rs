//! This module is responsible for verifying that required external command-line
//! tools are installed and available in the system's `PATH`.

use std::process::{Command, Stdio};

/// A utility macro to check for a command's existence.
///
/// It executes the given command with a `--version` flag and checks if the
/// command runs successfully. Output is suppressed.
macro_rules! run_version_command {
    ($cmd:literal) => {
        Command::new($cmd)
            .stdout(Stdio::null()) // do not print anything to stdout
            .stderr(Stdio::null()) // do not print anything to stderr
            .arg("--version") // minimal output to detect existence
            .status() // status would be error if missing
            .is_ok()
    };
}

/// Represents an external tool dependency required by the application.
#[derive(Clone, Debug)]
pub enum Dependency {
    /// The Bun JavaScript runtime.
    Bun,
    /// The Git version control system.
    /// This dependency is only required when the `git` feature is enabled.
    #[cfg(feature = "git")]
    Git,
}

/// A type alias for a tuple pairing a `Dependency` with its existence check
/// function.
type DependencyKey = (Dependency, fn() -> bool);

/// A static list of all required dependencies and their corresponding check
/// functions.
const DEPENDENCIES: &[DependencyKey] = &[
    (Dependency::Bun, check_bun_exists),
    #[cfg(feature = "git")]
    (Dependency::Git, check_git_exists),
];

/// Validates that all required external dependencies are installed.
///
/// This function iterates through the `DEPENDENCIES` list and executes the
/// check function for each one.
///
/// # Returns
///
/// - `Ok(())` if all dependencies are found.
/// - `Err(Vec<Dependency>)` containing a list of all missing dependencies if
///   any are not found.
pub fn validate_dependencies() -> Result<(), Vec<Dependency>> {
    match DEPENDENCIES
        .iter()
        .filter(|(_, check)| !check())
        .map(|(dependency, _)| dependency.clone())
        .collect::<Vec<_>>()
    {
        missing if missing.is_empty() => Ok(()),
        missing => Err(missing),
    }
}

/// Checks if the `bun` command is available in the system's `PATH`.
fn check_bun_exists() -> bool {
    run_version_command!("bun")
}

/// Checks if the `git` command is available in the system's `PATH`.
#[cfg(feature = "git")]
fn check_git_exists() -> bool {
    run_version_command!("git")
}
