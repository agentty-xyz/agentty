//! Writing and `--check` of reference pages against an in-memory host.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use super::{ApiDocs, Host};

/// Repository root of every fixture.
const ROOT: &str = "repo";
/// Front matter of a page that opts in.
const OPTED_IN: &str = "+++\ntitle = \"Page\"\n[extra]\napi_reference = true\n+++\n";
/// Constant files of [`number_host`] pages that resolve.
const LISTED: &str = r#"["crates/a/src/limits.rs"]"#;

/// In-memory pages and sources, with switchable listing and write failures.
#[derive(Default)]
struct MemoryHost {
    fail_listing: bool,
    fail_writes: bool,
    files: RefCell<BTreeMap<PathBuf, String>>,
    unreadable_page: bool,
}

impl MemoryHost {
    /// Returns a host holding `pages`, by name under the content directory.
    fn with_pages(pages: &[(&str, String)]) -> Self {
        let host = Self::default();
        for (name, text) in pages {
            host.files
                .borrow_mut()
                .insert(page_path(name), text.clone());
        }

        host
    }

    fn page(&self, name: &str) -> String {
        self.files.borrow()[&page_path(name)].clone()
    }

    fn run(&self, check: bool) -> Result<String, String> {
        ApiDocs { host: self }.run(Path::new(ROOT), check)
    }
}

impl Host for MemoryHost {
    fn pages(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        if self.fail_listing {
            return Err(io::Error::other("listing denied"));
        }
        let mut pages: Vec<PathBuf> = self
            .files
            .borrow()
            .keys()
            .filter(|path| path.starts_with(directory))
            .cloned()
            .collect();
        if self.unreadable_page {
            pages.push(directory.join("gone.md"));
        }

        Ok(pages)
    }

    fn read(&self, path: &Path) -> io::Result<String> {
        self.files
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn write(&self, path: &Path, contents: &str) -> io::Result<()> {
        if self.fail_writes {
            return Err(io::Error::other("write denied"));
        }
        self.files
            .borrow_mut()
            .insert(path.to_path_buf(), contents.to_string());

        Ok(())
    }
}

/// Returns where the page `name` lives.
fn page_path(name: &str) -> PathBuf {
    Path::new(ROOT).join("docs/site/content").join(name)
}

/// Returns a host with `limits.rs` and one page whose front matter lists
/// `constants` and whose body is `body`.
fn number_host(constants: &str, body: &str) -> MemoryHost {
    let front = OPTED_IN.replace(
        "api_reference = true",
        &format!("api_reference = true\napi_constants = {constants}"),
    );
    let host = MemoryHost::with_pages(&[("numbers.md", format!("{front}\n{body}\n"))]);
    host.files.borrow_mut().insert(
        Path::new(ROOT).join("crates/a/src/limits.rs"),
        "pub struct Limits;\nimpl Limits {\n    const MAX: usize = 2 * 1024;\n    const BAD: \
         usize = f();\n}"
            .to_string(),
    );

    host
}

#[test]
fn unreadable_inputs_and_failed_writes_fail_the_run() {
    // Arrange
    let listing = MemoryHost {
        fail_listing: true,
        ..MemoryHost::default()
    };
    let page_read = MemoryHost {
        unreadable_page: true,
        ..MemoryHost::default()
    };
    let front_matter = MemoryHost::with_pages(&[("bad.md", "+++\ntitle = \n+++\n".to_string())]);
    let mut write = number_host(LISTED, "At most 1<!--=Limits::MAX-->.");
    write.fail_writes = true;

    // Act
    let results = [&listing, &page_read, &front_matter, &write].map(|host| host.run(false));

    // Assert
    let [listing, page_read, front_matter, write] =
        results.map(|result| result.expect_err("fails"));
    assert_eq!(
        listing,
        "Failed to list repo/docs/site/content: listing denied"
    );
    assert!(
        page_read.starts_with("Failed to read repo/docs/site/content/gone.md:"),
        "{page_read}"
    );
    assert!(
        front_matter.starts_with("docs/site/content/bad.md: invalid front matter:"),
        "{front_matter}"
    );
    assert_eq!(
        write,
        "Failed to write docs/site/content/numbers.md: write denied"
    );
}

#[test]
fn markers_on_a_page_that_does_not_opt_in_fail_the_run() {
    // Arrange
    let pages = [
        "+++\ntitle = \"A\"\n[extra]\napi_reference = false\n+++\n".to_string(),
        "+++\ntitle = \"A\"\n[extra]\napi_reference = \"true\"\n+++\n".to_string(),
        "+++\ntitle = \"A\"\napi_reference = true\n+++\n".to_string(),
        "+++\r\ntitle = \"A\"\r\n[extra]\r\napi_reference = true\r\n+++\r\n".to_string(),
        format!("\u{feff}{OPTED_IN}"),
        format!("\n{OPTED_IN}"),
        String::new(),
    ];

    // Act
    let errors: Vec<String> = pages
        .iter()
        .map(|front| {
            let body = "At most 9<!--=MAX--> nodes, 3<!-- =MAX--> more.";
            MemoryHost::with_pages(&[("page.md", format!("{front}\n{body}\n"))])
                .run(true)
                .expect_err("the markers are not read")
        })
        .collect();

    // Assert
    for error in &errors {
        assert_eq!(error.lines().count(), 2, "{error}");
        assert!(
            error.lines().all(|line| line.ends_with(
                "bound number marker `<!--=` on a page whose front matter does not start with \
                 `+++` and set `api_reference = true` under `[extra]`"
            )),
            "{error}"
        );
    }
    assert!(
        errors[0].starts_with("docs/site/content/page.md:7: "),
        "{}",
        errors[0]
    );
}

#[test]
fn bound_numbers_follow_their_constants_and_report_when_stale() {
    // Arrange
    let current = number_host(
        LISTED,
        "At most 2<!--=Limits::MAX:KiB--> KiB or 2,048<!--=Limits::MAX-->.",
    );
    let stale = number_host(
        LISTED,
        "At most 4<!--=Limits::MAX:KiB--> KiB or 1,024<!--=Limits::MAX-->.",
    );

    // Act
    let checked = stale.run(true);
    let written = stale.run(false);
    let unchanged = current.run(true);

    // Assert
    let message = |written: &str, value: &str, unit: &str| {
        format!(
            "docs/site/content/numbers.md:8: {written} should be {value}, the value of \
             `Limits::MAX`{unit}; run `cargo run -q --locked -p xtask -- api-docs`"
        )
    };
    assert_eq!(
        checked,
        Err([
            message("4", "2", " (2048 bytes, written in KiB)"),
            message("1,024", "2,048", "")
        ]
        .join("\n"))
    );
    assert_eq!(
        written.as_deref(),
        Ok("API reference numbers written (2 bound numbers on 1 pages).")
    );
    assert_eq!(stale.page("numbers.md"), current.page("numbers.md"));
    assert_eq!(
        unchanged.as_deref(),
        Ok("API reference numbers are current (2 bound numbers on 1 pages).")
    );
}

#[test]
fn numbers_report_bad_constant_lists_markers_and_constants() {
    // Arrange
    let hosts = [
        number_host(
            r#"["../limits.rs", "crates/a/src/missing.rs"]"#,
            "One 2<!--=Limits::MAX:KiB--> KiB.",
        ),
        number_host(LISTED, "Broken 1,00<!--=Limits::MAX-->."),
        number_host(
            LISTED,
            "Gone 8<!--=Limits::GONE--> and 9<!--=Limits::BAD-->.",
        ),
    ];

    // Act
    let errors = hosts.map(|host| host.run(true).expect_err("the page fails"));

    // Assert
    assert_eq!(
        errors[0].lines().take(2).collect::<Vec<_>>()[0],
        "docs/site/content/numbers.md: `api_constants` names ../limits.rs, which is not a Rust \
         file relative to the repository root"
    );
    assert!(
        errors[0]
            .contains("docs/site/content/numbers.md: Failed to read repo/crates/a/src/missing.rs:"),
        "{}",
        errors[0]
    );
    assert!(
        errors[1].starts_with(
            "docs/site/content/numbers.md:8: `1,00<!--=Limits::MAX-->` needs a number"
        ),
        "{}",
        errors[1]
    );
    assert_eq!(
        errors[2],
        "docs/site/content/numbers.md:8: `Limits::GONE` is not a constant of \
         crates/a/src/limits.rs, the page's `api_constants` files; rename the marker to the \
         constant's current name, list the file that defines it, or write `<!--=-->` to leave the \
         number unbound\ndocs/site/content/numbers.md:8: `Limits::BAD` in crates/a/src/limits.rs: \
         `f()` is not an integer literal, another constant, `+`, `-`, `*`, `<<`, or parentheses"
    );
}
