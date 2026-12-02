//! Delegated-answer tests: which quotes a cited line verifies, how
//! locations are read from a worktree, and how the result is rendered.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::{CUT_MARK, DelegateAnswer, UNCITED, UNVERIFIED_HINT, quote_matches};
use crate::file_system::LocalFileSystem;
use crate::read::ReadTool;
use crate::schema_contract;

/// A worktree in a directory of its own, beside a file outside it.
struct Worktree {
    directory: TempDir,
}

impl Worktree {
    /// Creates the worktree with a source file, a file with CRLF line
    /// endings, a file whose second line is not UTF-8, and symbolic links
    /// to a file inside and to one outside it.
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().join("repo");
        std::fs::create_dir_all(root.join("src")).expect("source directory");
        let files: [(&str, &[u8]); 4] = [
            (
                "repo/src/lib.rs",
                b"fn main() {\n\tlet answer = 42; // the answer\n}\n",
            ),
            ("repo/crlf.txt", b"first line here\r\nsecond line here\r\n"),
            ("repo/binary.bin", b"a readable line\n\xff\xfe not text\n"),
            ("outside.txt", b"outside the worktree\n"),
        ];
        for (path, content) in files {
            std::fs::write(directory.path().join(path), content).expect("fixture file");
        }
        std::os::unix::fs::symlink("src/lib.rs", root.join("link.rs")).expect("inner link");
        std::os::unix::fs::symlink("../outside.txt", root.join("escape.txt")).expect("outer link");

        Self { directory }
    }

    fn root(&self) -> PathBuf {
        self.directory.path().join("repo")
    }

    fn reader(&self) -> ReadTool {
        ReadTool::with_git(
            Arc::new(LocalFileSystem),
            self.root(),
            PathBuf::from("git"),
            None,
        )
    }
}

/// Returns the answer `summary` that found something at `locations`, each
/// a path, a line, and a quote.
fn answer(summary: &str, locations: &[(&str, u64, &str)]) -> DelegateAnswer {
    let locations = locations
        .iter()
        .map(|(path, line, quote)| json!({"path": path, "line": line, "quote": quote}))
        .collect::<Vec<_>>();

    DelegateAnswer::parse(json!({"found": true, "locations": locations, "summary": summary}))
        .expect("answer")
}

fn cap(bytes: usize) -> NonZeroUsize {
    NonZeroUsize::new(bytes).expect("nonzero cap")
}

fn absolute(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
fn a_quote_verifies_as_its_whole_trimmed_line_or_a_long_enough_part_of_it() {
    // Arrange
    let line = "\tlet answer = 42; // the answer";
    let cases = [
        (
            "the whole line",
            line,
            "\tlet answer = 42; // the answer",
            true,
        ),
        (
            "the trimmed line",
            line,
            "let answer = 42; // the answer",
            true,
        ),
        (
            "surrounding whitespace",
            line,
            "  let answer = 42; // the answer \r\n",
            true,
        ),
        ("a part of the line", line, "answer = 42;", true),
        ("a short whole line", "  }\r", "}", true),
        ("a part under eight bytes", line, "= 42;", false),
        ("a made-up quote", line, "let answer = 43;", false),
        ("another letter case", line, "LET ANSWER = 42;", false),
        (
            "a space for a tab inside",
            "a\tlong enough",
            "a long enough",
            false,
        ),
        (
            "a quote that spans lines",
            line,
            "let answer = 42;\n}",
            false,
        ),
        ("an empty quote", line, "", false),
        ("a blank quote", "   ", " \t ", false),
        ("an empty line", "", "anything at all", false),
    ];

    for (name, line, quote, expected) in cases {
        // Act
        let matches = quote_matches(line, quote);

        // Assert
        assert_eq!(matches, expected, "{name}");
    }
}

#[tokio::test]
async fn locations_are_checked_against_the_lines_the_read_tool_reads() {
    // Arrange
    let worktree = Worktree::new();
    let inside = absolute(&worktree.root().join("src/lib.rs"));
    let outside = absolute(&worktree.directory.path().join("outside.txt"));
    let root = absolute(&worktree.root());
    let cases: Vec<(&str, u64, &str, Option<&str>)> = vec![
        ("src/lib.rs", 1, "fn main() {", None),
        ("src/lib.rs", 2, "let answer = 42;", None),
        (&inside, 3, "}", None),
        ("crlf.txt", 2, "second line here", None),
        ("binary.bin", 1, "a readable line", None),
        (
            "crlf.txt",
            1,
            "second line here",
            Some("the line reads `first line here`"),
        ),
        (
            "src/lib.rs",
            3,
            "let answer = 43;",
            Some("the line reads `}`"),
        ),
        (
            "src/lib.rs",
            9,
            "fn main() {",
            Some("the line cannot be read"),
        ),
        ("binary.bin", 2, "not text", Some("the line cannot be read")),
        (
            "src/missing.rs",
            1,
            "fn main() {",
            Some("the line cannot be read"),
        ),
        ("src", 1, "fn main() {", Some("the line cannot be read")),
        (
            "../outside.txt",
            1,
            "outside the worktree",
            Some("the line cannot be read"),
        ),
        (
            &outside,
            1,
            "outside the worktree",
            Some("the line cannot be read"),
        ),
        (&root, 1, "fn main() {", Some("the line cannot be read")),
        ("link.rs", 1, "fn main() {", Some("the line cannot be read")),
        (
            "escape.txt",
            1,
            "outside the worktree",
            Some("the line cannot be read"),
        ),
    ];
    let locations = cases
        .iter()
        .map(|(path, line, quote, _)| (*path, *line, *quote))
        .collect::<Vec<_>>();
    let answer = answer("It is in main.", &locations);

    // Act
    let verification = answer.verify(&worktree.reader()).await;
    let result: Value =
        serde_json::from_str(&answer.to_result(&verification, cap(64 * 1024))).expect("result");
    let correction = answer.correction(&verification);

    // Assert
    assert!(!verification.verified());
    assert_eq!(result["status"], "unverified");
    assert_eq!(result["hint"], UNVERIFIED_HINT);
    for (index, (path, line, quote, mismatch)) in cases.iter().enumerate() {
        let location = &result["locations"][index];
        let expected = match mismatch {
            Some(_) => json!({"path": path, "line": line, "quote": quote, "verified": false}),
            None => json!({"path": path, "line": line, "quote": quote}),
        };
        assert_eq!(location, &expected, "location {index}");
        let feedback = format!("\n- `{path}` line {line}: ");
        match mismatch {
            Some(found) => assert!(
                correction.contains(&format!("{feedback}{found}")),
                "location {index}: {correction}"
            ),
            None => assert!(!correction.contains(&feedback), "location {index}"),
        }
    }
    assert!(!correction.contains(UNCITED));
}

#[tokio::test]
async fn an_answer_whose_locations_all_match_is_verified() {
    // Arrange
    let worktree = Worktree::new();
    let answer = answer("It is in main.", &[("src/lib.rs", 2, "let answer = 42;")]);

    // Act
    let verification = answer.verify(&worktree.reader()).await;
    let result: Value =
        serde_json::from_str(&answer.to_result(&verification, cap(1024))).expect("result");

    // Assert
    assert!(verification.verified());
    assert_eq!(
        result,
        json!({
            "locations": [{"path": "src/lib.rs", "line": 2, "quote": "let answer = 42;"}],
            "status": "verified",
            "summary": "It is in main.",
        })
    );
}

#[tokio::test]
async fn an_answer_without_locations_is_verified_only_when_it_found_nothing() {
    // Arrange
    let worktree = Worktree::new();
    let nothing = DelegateAnswer::parse(json!({
        "found": false,
        "locations": [],
        "summary": "Nothing declares it; I searched src.",
    }))
    .expect("answer");
    let uncited = answer("It is in main.", &[]);

    // Act
    let nothing_found = nothing.verify(&worktree.reader()).await;
    let nothing_cited = uncited.verify(&worktree.reader()).await;
    let result: Value =
        serde_json::from_str(&uncited.to_result(&nothing_cited, cap(1024))).expect("result");

    // Assert
    assert!(nothing_found.verified());
    assert!(!nothing_cited.verified());
    assert_eq!(result["status"], "unverified");
    assert_eq!(result["locations"], json!([]));
    assert!(uncited.correction(&nothing_cited).contains(UNCITED));
}

#[tokio::test]
async fn a_result_over_the_cap_drops_locations_then_cuts_the_summary_and_stays_json() {
    // Arrange
    let worktree = Worktree::new();
    let summary = "The añswer is \"42\".".repeat(8);
    let locations = [
        ("src/lib.rs", 1, "fn main() {"),
        ("src/lib.rs", 2, "let answer = 42;"),
        ("crlf.txt", 1, "first line here"),
    ];
    let answer = answer(&summary, &locations);
    let verification = answer.verify(&worktree.reader()).await;
    let whole = answer.to_result(&verification, cap(64 * 1024));
    let one_location = answer.render(&verification, &summary, 1).len();
    let no_location = answer.render(&verification, &summary, 0).len();
    let fixed_fields = answer.render(&verification, CUT_MARK, 0).len();
    let cases = [
        (whole.len() - 1, 2),
        (one_location, 1),
        (no_location - 1, 0),
        (fixed_fields, 0),
        (1, 0),
    ];

    for (max_bytes, expected_kept) in cases {
        // Act
        let result = answer.to_result(&verification, cap(max_bytes));

        // Assert
        let value: Value = serde_json::from_str(&result).expect("valid JSON");
        let kept = value["locations"].as_array().expect("locations").len();
        let cut = value["summary"].as_str().expect("summary");
        assert_eq!(value["status"], "verified", "{max_bytes}");
        assert_eq!(kept, expected_kept, "{max_bytes}");
        assert_eq!(
            value["omitted_locations"],
            json!(locations.len() - kept),
            "{max_bytes}"
        );
        if kept > 0 {
            assert_eq!(cut, summary, "{max_bytes}");
        } else {
            assert!(cut.ends_with(CUT_MARK), "{max_bytes}: {cut}");
            assert!(summary.starts_with(cut.trim_end_matches(CUT_MARK)));
        }
        // Only a cap below the fixed fields is exceeded.
        assert_eq!(
            result.len() <= max_bytes,
            max_bytes >= fixed_fields,
            "{max_bytes}"
        );
    }
    assert_eq!(whole.len(), answer.render(&verification, &summary, 3).len());
}

#[test]
fn output_outside_the_answer_schema_is_no_answer() {
    // Arrange
    let schema = schema_contract::delegate_answer_schema().expect("schema");
    let valid = json!({
        "found": true,
        "locations": [{"path": "a.rs", "line": 1, "quote": "fn a() {}"}],
        "summary": "Here.",
    });
    let cut_short = json!("{\"summary\": \"It is");
    let line_zero = json!({
        "found": true,
        "locations": [{"path": "a.rs", "line": 0, "quote": "fn a() {}"}],
        "summary": "Here.",
    });
    let too_many = json!({
        "found": true,
        "locations": vec![valid["locations"][0].clone(); 13],
        "summary": "Here.",
    });
    let long_quote = json!({
        "found": true,
        "locations": [{"path": "a.rs", "line": 1, "quote": "x".repeat(241)}],
        "summary": "Here.",
    });

    // Act
    let accepted = [&valid, &cut_short, &line_zero, &too_many, &long_quote]
        .map(|output| schema.validate_value(output).is_ok());
    let parsed =
        [valid, cut_short, line_zero].map(|output| DelegateAnswer::parse(output).is_some());

    // Assert
    assert_eq!(accepted, [true, false, false, false, false]);
    assert_eq!(parsed, [true, false, false]);
}
