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

mod validate_dependencies;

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
}
