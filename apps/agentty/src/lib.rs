//! Agentty application library.
//!
//! The binary composition root uses these layered modules to run the terminal
//! application, while integration tests use the same surface to exercise
//! workflows without duplicating production wiring. Reusable provider, Git,
//! protocol, and terminal-text APIs live in their dedicated workspace crates.

pub mod analytics;
pub mod app;
pub mod domain;
pub mod infra;
pub mod presentation;
/// Terminal rendering components, pages, and formatting helpers.
pub mod ui;

pub mod runtime;

/// Temporary diagnostics: appends lines to `$AGENTTY_ROOT/diag.log`.
#[doc(hidden)]
pub mod diag {
    use std::io::Write as _;
    use std::sync::OnceLock;
    use std::time::Instant;

    static START: OnceLock<Instant> = OnceLock::new();

    /// Appends one line.
    pub fn write(line: std::fmt::Arguments<'_>) {
        let Some(root) = std::env::var_os("AGENTTY_ROOT") else {
            return;
        };
        let start = START.get_or_init(Instant::now);
        let path = std::path::Path::new(&root).join("diag.log");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{:>9.3} {line}", start.elapsed().as_secs_f64());
        }
    }
}

/// Temporary diagnostics macro.
#[macro_export]
macro_rules! diag {
    ($($arg:tt)*) => {
        $crate::diag::write(format_args!($($arg)*))
    };
}

#[cfg(test)]
#[path = "test_support_test.rs"]
pub(crate) mod test_support;

// Public convenience re-exports.
pub use infra::db;
