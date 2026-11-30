//! Generation and `--check` of reference pages against an in-memory host.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use super::{ApiDocs, Host};
use crate::api_doc::block::NOTE;

/// Repository root of every fixture.
const ROOT: &str = "repo";
/// Front matter of a page that opts in.
const OPTED_IN: &str = "+++\ntitle = \"Page\"\n[extra]\napi_reference = true\n+++\n";
/// Schema every fixture block reads.
const SCHEMA: &str = r#"{"$defs": {"Kind": {"enum": ["a", "b"]}}}"#;
/// The table rendered from [`SCHEMA`], as written between the markers.
const TABLE: &str = "\n\n| Value |\n| ----- |\n| `a`   |\n| `b`   |\n\n";

/// In-memory pages and sources, with switchable listing and write failures.
#[derive(Default)]
struct MemoryHost {
    fail_listing: bool,
    fail_writes: bool,
    files: RefCell<BTreeMap<PathBuf, String>>,
    unreadable_page: bool,
}

impl MemoryHost {
    /// Returns a host holding [`SCHEMA`] and `pages`, by name under the
    /// content directory.
    fn with_pages(pages: &[(&str, String)]) -> Self {
        let host = Self::default();
        host.files.borrow_mut().insert(
            Path::new(ROOT).join("crates/a/schema/kind.json"),
            SCHEMA.to_string(),
        );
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

/// Returns an opted-in page with one block of `words` holding `body`.
fn page(words: &str, body: &str) -> String {
    format!(
        "{OPTED_IN}\nIntro.\n\n<!-- api-docs:begin {words} {NOTE} -->{body}<!-- api-docs:end -->\n"
    )
}

#[test]
fn write_fills_stale_blocks_and_leaves_blocks_that_render_alike() {
    // Arrange
    let unpadded = "\n\n|Value|\n|-|\n|`a`|\n|`b`|\n\n";
    let host = MemoryHost::with_pages(&[
        (
            "empty.md",
            page("variants crates/a/schema/kind.json#Kind", "\n\n"),
        ),
        (
            "unpadded.md",
            page("variants crates/a/schema/kind.json#Kind", unpadded),
        ),
        (
            "plain.md",
            "+++\ntitle = \"Plain\"\n+++\n`<!-- api-docs:end -->`\n".to_string(),
        ),
        ("bare.md", "No front matter.\n".to_string()),
    ]);

    // Act
    let written = host.run(false);
    let checked = host.run(true);

    // Assert
    assert_eq!(
        written.as_deref(),
        Ok("API reference tables generated (2 blocks on 2 pages).")
    );
    assert_eq!(
        host.page("empty.md"),
        page("variants crates/a/schema/kind.json#Kind", TABLE)
    );
    assert_eq!(
        host.page("unpadded.md"),
        page("variants crates/a/schema/kind.json#Kind", unpadded)
    );
    assert_eq!(
        checked.as_deref(),
        Ok("API reference tables are current (2 blocks on 2 pages).")
    );
}

#[test]
fn check_reports_a_stale_or_hand_edited_block_with_the_command() {
    // Arrange
    let edited = TABLE.replace("`b`", "`c`");
    let host = MemoryHost::with_pages(&[
        (
            "edited.md",
            page("variants crates/a/schema/kind.json#Kind", &edited),
        ),
        (
            "root.md",
            page("variants crates/a/schema/values.json", "\n"),
        ),
    ]);
    host.files.borrow_mut().insert(
        Path::new(ROOT).join("crates/a/schema/values.json"),
        r#"{"enum": ["a"]}"#.to_string(),
    );

    // Act
    let checked = host.run(true);

    // Assert
    let stale = |page: &str, block: &str| {
        format!(
            "docs/site/content/{page}:9: block `{block}` is stale or was edited by hand; run \
             `cargo run -q --locked -p ag-xtask -- api-docs`. Text inside a generated block is \
             overwritten: change its source instead."
        )
    };
    assert_eq!(
        checked,
        Err([
            stale("edited.md", "variants crates/a/schema/kind.json#Kind"),
            stale("root.md", "variants crates/a/schema/values.json"),
        ]
        .join("\n"))
    );
    assert_eq!(
        host.page("edited.md"),
        page("variants crates/a/schema/kind.json#Kind", &edited)
    );
}

#[test]
fn check_accepts_layout_changes_and_rejects_every_change_of_meaning() {
    // Arrange
    let layouts = [
        TABLE.to_string(),
        "\n\n|Value|\n|-|\n|`a`|\n|`b`|\n\n".to_string(),
        "\n| Value |\n| --- |\n| ``a`` |\n| `b` |\n".to_string(),
    ];
    let meanings = [
        TABLE.replace("`b`", "`c`"),
        TABLE.replace("| `b`   |\n", ""),
        TABLE.replace("`b`", "b  "),
        TABLE.replace("| `a`   |\n| `b`   |", "| `b`   |\n| `a`   |"),
        TABLE.replace("Value", "Kind "),
    ];
    let checked = |body: &str| {
        MemoryHost::with_pages(&[(
            "page.md",
            page("variants crates/a/schema/kind.json#Kind", body),
        )])
        .run(true)
    };

    // Act
    let accepted: Vec<bool> = layouts.iter().map(|body| checked(body).is_ok()).collect();
    let rejected: Vec<bool> = meanings.iter().map(|body| checked(body).is_err()).collect();

    // Assert
    assert_eq!(accepted, [true; 3]);
    assert_eq!(rejected, [true; 5]);
}

#[test]
fn check_accepts_mdformat_escapes_and_rejects_swapped_columns_and_plain_code() {
    // Arrange
    let schema = r#"{"oneOf": [{"const": "a", "description": "Sees [b] *c*."}]}"#;
    let table =
        "\n\n| Value | Description   |\n| ----- | ------------- |\n| `a`   | Sees [b] *c*. |\n\n";
    let bodies = [
        table.to_string(),
        table.replace("Sees [b] *c*. ", "Sees \\[b\\] *c*."),
        table.replace("Sees [b] *c*. ", "Sees [b] _c_.  "),
        table.replace("| Value | Description   |", "| Description   | Value |"),
        table.replace("| `a`   | Sees [b] *c*. |", "| Sees [b] *c*. | `a`   |"),
        table.replace("`a`", "a  "),
        table.replace("*c*", "c  "),
    ];
    let checked = |body: &str| {
        let host =
            MemoryHost::with_pages(&[("page.md", page("variants crates/a/schema/one.json", body))]);
        host.files.borrow_mut().insert(
            Path::new(ROOT).join("crates/a/schema/one.json"),
            schema.to_string(),
        );

        host.run(true).is_ok()
    };

    // Act
    let results: Vec<bool> = bodies.iter().map(|body| checked(body)).collect();

    // Assert
    assert_eq!(results, [true, true, true, false, false, false, false]);
}

#[test]
fn every_block_and_source_failure_is_reported_with_its_page_and_line() {
    // Arrange
    let host = MemoryHost::with_pages(&[
        ("markers.md", format!("{OPTED_IN}\n<!-- api-docs:end -->\n")),
        (
            "sources.md",
            [
                page("variants ../kind.json", "\n"),
                page("variants /kind.json", "\n"),
                page("variants crates/a/schema/kind.txt", "\n"),
                page("variants crates/a/schema/missing.json", "\n"),
                page("variants crates/a/schema/broken.json", "\n"),
                page("tables crates/a/schema/kind.json", "\n"),
                page("variants crates/a/kind.json", "\n"),
            ]
            .concat()
            .replace(&format!("\n{OPTED_IN}"), "\n"),
        ),
    ]);
    host.files.borrow_mut().insert(
        Path::new(ROOT).join("crates/a/schema/broken.json"),
        "not json".to_string(),
    );

    // Act
    let result = host.run(false);

    // Assert
    let errors = result.expect_err("every block fails");
    let lines: Vec<&str> = errors.lines().collect();
    assert_eq!(
        lines[0],
        "docs/site/content/markers.md:7: end marker without a begin marker"
    );
    let not_committed = |line: usize, source: &str| {
        format!(
            "docs/site/content/sources.md:{line}: source {source} is not a committed schema: name \
             a `.json` file in a `crates/<crate>/schema/` directory"
        )
    };
    assert_eq!(
        lines[1..4],
        [
            not_committed(9, "../kind.json"),
            not_committed(14, "/kind.json"),
            not_committed(19, "crates/a/schema/kind.txt"),
        ]
    );
    assert!(
        lines[4].starts_with(
            "docs/site/content/sources.md:24: Failed to read repo/crates/a/schema/missing.json:"
        ),
        "{errors}"
    );
    assert!(
        lines[5].starts_with(
            "docs/site/content/sources.md:29: crates/a/schema/broken.json is not JSON:"
        ),
        "{errors}"
    );
    assert_eq!(
        lines[6..],
        [
            "docs/site/content/sources.md:34: unknown renderer `tables`".to_string(),
            not_committed(39, "crates/a/kind.json"),
        ]
    );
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
    let mut write = MemoryHost::with_pages(&[(
        "empty.md",
        page("variants crates/a/schema/kind.json#Kind", "\n"),
    )]);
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
        "Failed to write docs/site/content/empty.md: write denied"
    );
}

#[test]
fn markers_on_a_page_that_does_not_opt_in_fail_the_run() {
    // Arrange
    let block = format!(
        "<!-- api-docs:begin variants crates/a/schema/kind.json#Kind {NOTE} -->{TABLE}<!-- \
         api-docs:end -->\n"
    );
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
            MemoryHost::with_pages(&[("page.md", format!("{front}\n{block}"))])
                .run(true)
                .expect_err("the markers are not read")
        })
        .collect();

    // Assert
    for error in &errors {
        assert!(
            error.ends_with(
                "`api-docs` marker on a page whose front matter does not start with `+++` and set \
                 `api_reference = true` under `[extra]`"
            ),
            "{error}"
        );
        assert_eq!(error.lines().count(), 2, "{error}");
    }
}
