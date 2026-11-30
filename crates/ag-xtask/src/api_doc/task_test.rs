//! Generation and `--check` of reference pages against an in-memory host.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use super::{ApiDocs, Host, RealHost};
use crate::api_doc::block::{Block, NOTE};
use crate::api_doc::source;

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
    fail_listing: Option<&'static str>,
    fail_writes: bool,
    files: RefCell<BTreeMap<PathBuf, String>>,
    rust_reads: Cell<usize>,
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
    fn files(&self, directory: &Path, extension: &str) -> io::Result<Vec<PathBuf>> {
        if self.fail_listing == Some(extension) {
            return Err(io::Error::other("listing denied"));
        }
        let mut files: Vec<PathBuf> = self
            .files
            .borrow()
            .keys()
            .filter(|path| path.starts_with(directory))
            .filter(|path| path.extension().is_some_and(|found| found == extension))
            .cloned()
            .collect();
        if self.unreadable_page && extension == "md" {
            files.push(directory.join("gone.md"));
        }

        Ok(files)
    }

    fn read(&self, path: &Path) -> io::Result<String> {
        if path.extension().is_some_and(|extension| extension == "rs") {
            self.rust_reads.set(self.rust_reads.get() + 1);
        }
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
        Ok("API reference tables generated (2 blocks and 0 bound numbers on 2 pages).")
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
        Ok("API reference tables are current (2 blocks and 0 bound numbers on 2 pages).")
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
            "docs/site/content/sources.md:{line}: source {source} is neither a `.json` file in a \
             `crates/<crate>/schema/` directory nor a `.rs` file under a `crates/<crate>/src/` \
             directory"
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
        fail_listing: Some("md"),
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

/// Returns a host whose crate `crates/a/src` holds `files`, by name, and
/// one page with a `methods` block for `Service` per entry of `targets`.
fn rust_host(files: &[(&str, &str)], targets: &[&str]) -> MemoryHost {
    let blocks = targets
        .iter()
        .map(|target| {
            format!("\n<!-- api-docs:begin methods {target} {NOTE} -->\n<!-- api-docs:end -->\n")
        })
        .collect::<Vec<_>>()
        .concat();
    let host = MemoryHost::with_pages(&[("methods.md", format!("{OPTED_IN}{blocks}"))]);
    for (name, text) in files {
        host.files.borrow_mut().insert(
            Path::new(ROOT).join("crates/a/src").join(name),
            (*text).to_string(),
        );
    }

    host
}

#[test]
fn methods_blocks_read_the_module_tree_of_the_crate_once() {
    // Arrange
    let host = rust_host(
        &[
            (
                "lib.rs",
                "pub struct Service;\nimpl Service {\n    /// Opens.\n    pub fn open(&self) \
                 {}\n}\nmod more;\n#[cfg(test)]\nmod support;",
            ),
            ("more.rs", "mod close;"),
            (
                "more/close.rs",
                "impl crate::Service {\n    /// Closes.\n    pub fn close(&self) {}\n}",
            ),
            (
                "support.rs",
                "impl crate::Service {\n    pub fn tested(&self) {}\n}",
            ),
            (
                "undeclared.rs",
                "impl crate::Service {\n    pub fn uncompiled(&self) {}\n}",
            ),
        ],
        &[
            "crates/a/src/lib.rs#Service",
            "crates/a/src/more/close.rs#Service",
        ],
    );

    // Act
    let written = host.run(false);

    // Assert
    assert_eq!(
        written.as_deref(),
        Ok("API reference tables generated (2 blocks and 0 bound numbers on 1 pages).")
    );
    let page = host.page("methods.md");
    assert_eq!(page.matches("| `open` ").count(), 2, "{page}");
    assert_eq!(page.matches("| `close` ").count(), 2, "{page}");
    assert!(
        page.contains("Opens.") && page.contains("Closes."),
        "{page}"
    );
    assert!(
        !page.contains("tested") && !page.contains("uncompiled"),
        "{page}"
    );
    assert_eq!(host.rust_reads.get(), 3);
}

/// Pins the rule the first version of the `methods` renderer broke: it read
/// only the file a block names, and missed every method of the type written
/// in another file of its crate. `ExecutionGraph` is defined in
/// `execution_graph/graph.rs`, and `worktree_settled` is the one public
/// method `node_pull_request.rs` adds to it; the fixture crate covers the
/// rule too, and this test checks it on a real crate's module tree.
#[test]
fn a_method_in_another_file_of_a_real_crate_is_listed() {
    // Arrange
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let block = Block {
        body: 0..0,
        hidden: false,
        line: 1,
        omit: Vec::new(),
        renderer: "methods".to_string(),
        source: "crates/ag-session/src/execution_graph/graph.rs".to_string(),
        target: Some("ExecutionGraph".to_string()),
    };

    // Act
    let table = ApiDocs { host: &RealHost }
        .crate_files(root, "crates/ag-session/src")
        .and_then(|files| source::render(&block, &files));

    // Assert
    let table = table.expect("the execution graph renders");
    assert!(table.contains("| `worktree_settled`"), "{table}");
}

#[test]
fn rust_sources_that_cannot_be_read_fail_their_block() {
    // Arrange
    let outside = rust_host(&[], &["tools/service.rs#Service"]);
    let beside = rust_host(&[], &["crates/a/tools/service.rs#Service"]);
    let invalid = rust_host(
        &[("lib.rs", "pub struct Service;\nfn {")],
        &["crates/a/src/lib.rs#Service"],
    );
    let mut unlisted = rust_host(&[("lib.rs", "")], &["crates/a/src/lib.rs#Service"]);
    unlisted.fail_listing = Some("rs");

    // Act
    let errors = [&outside, &beside, &invalid, &unlisted].map(|host| {
        host.run(true)
            .expect_err("the block fails")
            .split_once(": ")
            .expect("the error names its page and line")
            .1
            .to_string()
    });

    // Assert
    assert_eq!(
        errors[0],
        "source tools/service.rs is neither a `.json` file in a `crates/<crate>/schema/` \
         directory nor a `.rs` file under a `crates/<crate>/src/` directory"
    );
    assert_eq!(
        errors[1],
        "source crates/a/tools/service.rs is neither a `.json` file in a `crates/<crate>/schema/` \
         directory nor a `.rs` file under a `crates/<crate>/src/` directory"
    );
    assert!(
        errors[2].starts_with("crates/a/src/lib.rs:2:4: `syn` cannot parse this file:"),
        "{errors:?}"
    );
    assert_eq!(errors[3], "Failed to list crates/a/src: listing denied");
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

/// Constant files of [`number_host`] pages that resolve.
const LISTED: &str = r#"["crates/a/src/limits.rs"]"#;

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
             `Limits::MAX`{unit}; run `cargo run -q --locked -p ag-xtask -- api-docs`"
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
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(stale.page("numbers.md"), current.page("numbers.md"));
    assert_eq!(
        unchanged.as_deref(),
        Ok("API reference tables are current (0 blocks and 2 bound numbers on 1 pages).")
    );
}

#[test]
fn a_number_inside_a_generated_block_is_left_to_the_block() {
    // Arrange
    let body = format!(
        "<!-- api-docs:begin variants crates/a/schema/kind.json#Kind {NOTE} \
         -->\n8<!--=Limits::MAX-->\n<!-- api-docs:end -->"
    );
    let host = number_host(LISTED, &body);

    // Act
    let written = host.run(false);

    // Assert
    assert!(written.is_ok(), "{written:?}");
    assert!(
        host.page("numbers.md")
            .contains(&format!("{NOTE} -->{TABLE}<!--")),
        "{}",
        host.page("numbers.md")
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

#[test]
fn a_bound_number_on_a_page_that_does_not_opt_in_fails_the_run() {
    // Arrange
    let host = MemoryHost::with_pages(&[(
        "plain.md",
        "+++\ntitle = \"A\"\n[extra]\napi_constants = [\"crates/a/src/limits.rs\"]\n+++\n\nAt \
         most 9<!--=MAX--> nodes, 3<!-- =MAX--> more.\n"
            .to_string(),
    )]);

    // Act
    let error = host.run(true);

    // Assert
    let message = "bound number marker `<!--=` on a page whose front matter does not start with \
                   `+++` and set `api_reference = true` under `[extra]`";
    assert_eq!(
        error,
        Err(format!(
            "docs/site/content/plain.md:7: {message}\ndocs/site/content/plain.md:7: {message}"
        ))
    );
}
