//! Delegated-answer tests: which quotes a line verifies, how locations are
//! read from a worktree, what an answer's status is, and how the result is
//! rendered.

use std::fmt::Write as _;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::{
    AnswerStatus, CUT_MARK, DelegateAnswer, INVALID_PATH, NOT_FOUND_HINT, QUOTE_TOO_SHORT,
    TEXT_NOT_FOUND, UNCITED, UNVERIFIED_HINT, line_holds, nearest_line,
};
use crate::file_system::LocalFileSystem;
use crate::read::ReadTool;
use crate::schema_contract;

/// Source file of the fixture worktree.
const SOURCE: &str = "fn main() {\n\tlet answer = 42; // the answer\n}\n";

/// File of the fixture worktree with CRLF line endings.
const CRLF: &str = "first line here\r\nsecond line here\r\n";

/// A worktree in a directory of its own, beside a file outside it.
struct Worktree {
    directory: TempDir,
}

impl Worktree {
    /// Creates the worktree with a source file, a file with CRLF line
    /// endings, a file of twenty numbered lines, a file whose second line
    /// is not UTF-8, and symbolic links to a file inside and to one outside
    /// it.
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().join("repo");
        std::fs::create_dir_all(root.join("src")).expect("source directory");
        let numbered = numbered_lines();
        let files: [(&str, &[u8]); 5] = [
            ("repo/src/lib.rs", SOURCE.as_bytes()),
            ("repo/crlf.txt", CRLF.as_bytes()),
            ("repo/numbered.txt", numbered.as_bytes()),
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

/// Returns twenty lines, each `entry number NN of twenty`.
fn numbered_lines() -> String {
    let mut lines = String::new();
    for number in 1..=20 {
        let _ = writeln!(lines, "entry number {number:02} of twenty");
    }

    lines
}

/// Returns the answer `summary`, which found something or not, citing
/// `locations`, each a path, a line, and a quote.
fn answer(found: bool, summary: &str, locations: &[(&str, u64, &str)]) -> DelegateAnswer {
    let locations = locations
        .iter()
        .map(|(path, line, quote)| json!({"path": path, "line": line, "quote": quote}))
        .collect::<Vec<_>>();

    DelegateAnswer::parse(json!({"found": found, "locations": locations, "summary": summary}))
        .expect("answer")
}

fn cap(bytes: usize) -> NonZeroUsize {
    NonZeroUsize::new(bytes).expect("nonzero cap")
}

fn absolute(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
fn a_line_holds_a_quote_of_eight_bytes_that_is_the_trimmed_line_or_a_part_of_it() {
    // Arrange
    let line = "\tlet answer = 42; // the answer";
    let cases = [
        ("the whole line", line, line, true),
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
        (
            "eight bytes around spaces",
            "a b c d e f g h",
            "a b c d e f g h",
            true,
        ),
        ("eight bytes in four characters", "x = ääää;", "ääää", true),
        ("a short whole line", "  }\r", "}", false),
        ("a common whole line", "} else {", "} else {", false),
        (
            "seven bytes padded with spaces",
            "a b c d e f g",
            "a b c d e f g",
            false,
        ),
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
        let holds = line_holds(line, quote);

        // Assert
        assert_eq!(holds, expected, "{name}");
    }
}

#[test]
fn the_nearest_line_that_holds_the_quote_is_the_one_found() {
    // Arrange
    let content = "repeated text\nother words\nrepeated text\n\nrepeated text";
    let cases = [
        ("the cited line", 10, 12, "repeated text", Some(12)),
        (
            "a line after the cited one",
            10,
            11,
            "other words",
            Some(11),
        ),
        (
            "a line before the cited one",
            10,
            14,
            "other words",
            Some(11),
        ),
        ("the nearer of two", 10, 13, "repeated text", Some(12)),
        (
            "the earlier of two equally near",
            10,
            11,
            "repeated text",
            Some(10),
        ),
        (
            "a cited line outside the lines read",
            10,
            99,
            "repeated text",
            Some(14),
        ),
        ("a quote on no line", 10, 12, "missing text", None),
        ("a quote too short", 10, 13, "", None),
        ("a line numbered zero", 0, 0, "repeated text", None),
    ];

    for (name, start_line, cited, quote, expected) in cases {
        // Act
        let found = nearest_line(content, start_line, cited, quote);

        // Assert
        assert_eq!(found, expected.and_then(NonZeroU64::new), "{name}");
    }
}

#[tokio::test]
async fn locations_are_checked_against_the_lines_the_read_tool_reads() {
    // Arrange
    let worktree = Worktree::new();
    let inside = absolute(&worktree.root().join("src/lib.rs"));
    let outside = absolute(&worktree.directory.path().join("outside.txt"));
    let root = absolute(&worktree.root());
    let unreadable = "the path is a directory or cannot be read";
    let escapes = "the path is outside the repository";
    let past_the_end = "the line is past the end of the file";
    let (inside, outside, root) = (inside.as_str(), outside.as_str(), root.as_str());
    let cases = vec![
        ("src/lib.rs", 1, "fn main() {", Ok(1)),
        ("src/lib.rs", 2, "let answer = 42;", Ok(2)),
        (inside, 2, "// the answer", Ok(2)),
        ("crlf.txt", 2, "second line here", Ok(2)),
        ("binary.bin", 1, "a readable line", Ok(1)),
        // A line number miscounted by up to five lines, or past the end.
        ("crlf.txt", 1, "second line here", Ok(2)),
        ("numbered.txt", 9, "entry number 14 of twenty", Ok(14)),
        ("numbered.txt", 20, "entry number 15 of twenty", Ok(15)),
        ("numbered.txt", 25, "entry number 20 of twenty", Ok(20)),
        (
            "numbered.txt",
            3,
            "entry number 09 of twenty",
            Err(TEXT_NOT_FOUND),
        ),
        (
            "numbered.txt",
            18,
            "entry number 12 of twenty",
            Err(TEXT_NOT_FOUND),
        ),
        (
            "numbered.txt",
            40,
            "entry number 20 of twenty",
            Err(past_the_end),
        ),
        ("src/lib.rs", 3, "let answer = 43;", Err(TEXT_NOT_FOUND)),
        (inside, 3, "}", Err(QUOTE_TOO_SHORT)),
        (
            "binary.bin",
            2,
            "definitely not text",
            Err("the line and those around it are not readable text"),
        ),
        ("src/missing.rs", 1, "fn main() {", Err("no such file")),
        ("src", 1, "fn main() {", Err(unreadable)),
        ("link.rs", 1, "fn main() {", Err(unreadable)),
        (
            "../outside.txt",
            1,
            "outside the worktree",
            Err(INVALID_PATH),
        ),
        (root, 1, "fn main() {", Err(INVALID_PATH)),
        (outside, 1, "outside the worktree", Err(escapes)),
        ("escape.txt", 1, "outside the worktree", Err(escapes)),
    ];
    let locations = cases
        .iter()
        .map(|(path, line, quote, _)| (*path, *line, *quote))
        .collect::<Vec<_>>();
    let answer = answer(true, "It is in main.", &locations);

    // Act
    let verification = answer.verify(&worktree.reader()).await;
    let result: Value =
        serde_json::from_str(&answer.to_result(&verification, cap(64 * 1024))).expect("result");
    let correction = answer.correction(&verification);

    // Assert
    assert_eq!(verification.status(), AnswerStatus::Unverified);
    assert_eq!(result["status"], "unverified");
    assert_eq!(result["hint"], UNVERIFIED_HINT);
    for (index, (path, line, quote, check)) in cases.iter().enumerate() {
        // A verified location names the line that holds its quote.
        let expected = match check {
            Ok(found) => json!({"path": path, "line": found, "quote": quote}),
            Err(_) => json!({"path": path, "line": line, "quote": quote, "verified": false}),
        };
        assert_eq!(result["locations"][index], expected, "location {index}");
        let feedback = format!("\n- `{path}` line {line}: ");
        match check {
            Ok(_) => assert!(!correction.contains(&feedback), "location {index}"),
            Err(reason) => assert!(
                correction.contains(&format!("{feedback}{reason}\n")),
                "location {index}: {correction}"
            ),
        }
    }
    assert!(!correction.contains(UNCITED));
    // The correction says why a location failed, never what a file holds.
    let numbered = numbered_lines();
    for line in [SOURCE, CRLF, &numbered, "a readable line\nnot text"]
        .iter()
        .flat_map(|content| content.lines())
        .map(str::trim)
        .filter(|line| line.len() >= 8)
    {
        assert!(!correction.contains(line), "{line}: {correction}");
    }
}

#[tokio::test]
async fn an_answer_is_verified_only_with_matching_locations_and_not_found_only_without_any() {
    // Arrange
    let worktree = Worktree::new();
    let reader = worktree.reader();
    let right = ("src/lib.rs", 2, "let answer = 42;");
    let wrong = ("src/lib.rs", 2, "let answer = 43;");
    let cases = [
        ("every location matches", true, vec![right], "verified"),
        (
            "it matches though nothing was found",
            false,
            vec![right],
            "verified",
        ),
        (
            "one location does not match",
            true,
            vec![right, wrong],
            "unverified",
        ),
        ("a finding without locations", true, vec![], "unverified"),
        (
            "nothing found, with a location that fails",
            false,
            vec![wrong],
            "unverified",
        ),
        (
            "nothing found and nothing cited",
            false,
            vec![],
            "not_found",
        ),
    ];

    for (name, found, locations, status) in cases {
        let answer = answer(found, "It is defined in src/lib.rs.", &locations);

        // Act
        let verification = answer.verify(&reader).await;
        let result: Value =
            serde_json::from_str(&answer.to_result(&verification, cap(4096))).expect("result");

        // Assert
        assert_eq!(result["status"], status, "{name}");
        let hint = match verification.status() {
            AnswerStatus::Verified => Value::Null,
            AnswerStatus::NotFound => NOT_FOUND_HINT.into(),
            AnswerStatus::Unverified => UNVERIFIED_HINT.into(),
        };
        assert_eq!(result["hint"], hint, "{name}");
        assert_eq!(
            result["locations"].as_array().map(Vec::len),
            Some(locations.len()),
            "{name}"
        );
        assert_eq!(
            answer.correction(&verification).contains(UNCITED),
            found && locations.is_empty(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_corrected_answer_that_only_drops_its_citations_does_not_replace_the_first() {
    // Arrange
    let worktree = Worktree::new();
    let reader = worktree.reader();
    let cited = answer(
        true,
        "It is in main.",
        &[("src/lib.rs", 2, "let answer = 43;")],
    );
    let uncited = answer(true, "It is in main.", &[]);
    let nothing = answer(false, "It is in main.", &[]).verify(&reader).await;
    let supported = answer(
        true,
        "It is in main.",
        &[("src/lib.rs", 2, "let answer = 42;")],
    )
    .verify(&reader)
    .await;

    // Act
    let withdrawn = [
        cited.withdrawn_by(&nothing),
        cited.withdrawn_by(&supported),
        uncited.withdrawn_by(&nothing),
    ];

    // Assert
    assert_eq!(withdrawn, [true, false, false]);
    let correction = cited.correction(&cited.verify(&reader).await);
    assert!(!correction.contains("found") && !correction.to_lowercase().contains("drop"));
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
    let answer = answer(true, &summary, &locations);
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
