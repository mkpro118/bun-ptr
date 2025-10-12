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
    die!();
}
