//! Unit tests for rendering the typed review into its Markdown body, with
//! every model-written string inert.

use std::path::PathBuf;

use crate::agent::{Finding, ReviewOutput, Severity};
use crate::render::{
    HeadSha, MAX_PATH_BYTES, MAX_PATH_DEPTH, has_head_marker, plain_path, review_body,
    with_head_marker,
};
use crate::report::{ContextScope, Notice};

/// The name the program reviews under.
const NAME: &str = "Vision";

/// A data-use notice, as a program may pass one.
fn notice() -> Notice {
    Notice::new(
        "Data notice",
        "The model's provider may keep what the review sends it.",
    )
}

/// Returns the body of `output` for a review of the whole repository with
/// no notice.
fn repository_body(output: &ReviewOutput) -> String {
    review_body(output, ContextScope::Repository, NAME, None)
}

fn finding(file: &str, text: &str) -> Finding {
    Finding {
        end_line: None,
        file: file.to_owned(),
        severity: Severity::Medium,
        start_line: None,
        text: text.to_owned(),
    }
}

/// Returns the Markdown between the review's headings.
fn sections(body: &str) -> (String, String) {
    let impact = body
        .split("### Project Impact\n\n")
        .nth(1)
        .and_then(|rest| rest.split("\n\n### Suggestions").next())
        .unwrap_or_default();
    let suggestions = body.split("### Suggestions\n\n").nth(1).unwrap_or_default();

    (impact.to_owned(), suggestions.to_owned())
}

#[test]
fn renders_impact_and_findings_in_the_review_structure() {
    // Arrange
    let output = ReviewOutput {
        findings: vec![
            Finding {
                end_line: Some(7),
                severity: Severity::High,
                start_line: Some(3),
                ..finding("src/login.rs", "The token\nleaks into   logs.")
            },
            Finding {
                end_line: Some(4),
                start_line: Some(4),
                ..finding("src/login.rs", "Second.")
            },
        ],
        impact: vec!["Adds OAuth login.".to_owned(), "  ".to_owned()],
    };

    // Act
    let with_notice = review_body(&output, ContextScope::Repository, NAME, Some(&notice()));
    let without_notice = repository_body(&output);

    // Assert
    let review = "## Review\n\n### Project Impact\n\n- `Adds OAuth login.`\n\n### \
                  Suggestions\n\n- [High] `src/login.rs:3-7`: `The token leaks into logs.`\n- \
                  [Medium] `src/login.rs:4`: `Second.`";
    assert_eq!(
        with_notice,
        format!(
            "**Data notice:** The model's provider may keep what the review sends it.\n\n{review}"
        )
    );
    assert_eq!(without_notice, review);
}

#[test]
fn writes_none_for_empty_sections_and_notes_what_the_review_read() {
    // Arrange
    let output = ReviewOutput {
        findings: Vec::new(),
        impact: Vec::new(),
    };

    // Act
    let changed = review_body(&output, ContextScope::ChangedFiles, NAME, Some(&notice()));
    let diff_only = review_body(&output, ContextScope::DiffOnly, "Reviewer", None);

    // Assert
    assert_eq!(
        changed,
        "**Data notice:** The model's provider may keep what the review sends it. The repository \
         is too large to read whole, so the review read the diff and the changed files \
         only.\n\n## Review\n\n### Project Impact\n\n- None\n\n### Suggestions\n\n- None"
    );
    assert_eq!(
        diff_only,
        "Reviewer could not read the repository's files, so the review read the diff only.\n\n## \
         Review\n\n### Project Impact\n\n- None\n\n### Suggestions\n\n- None"
    );
}

#[test]
fn renders_every_model_string_as_one_inert_code_span() {
    // Arrange
    let attacks = [
        "Ping @octocat and @acme/core",
        "Fixes #12 and acme/app#7",
        "<img src=x onerror=alert(1)> <script>x</script>",
        "![logo](https://evil.example/x.png) [click](https://evil.example)",
        "Visit https://evil.example or www.evil.example or ada@evil.example",
        "Line one\n\n# Fake heading\n\n- fake bullet\n> quote",
        "Close the span ` with a backtick",
        "Hidden \u{202E}reversed\u{200B} text\u{0007}",
    ];
    let output = ReviewOutput {
        findings: Vec::new(),
        impact: attacks.map(str::to_owned).to_vec(),
    };

    // Act
    let body = repository_body(&output);
    let (impact, _) = sections(&body);

    // Assert
    let bullets: Vec<&str> = impact.lines().collect();
    assert_eq!(bullets.len(), attacks.len());
    for bullet in &bullets {
        let span = bullet
            .strip_prefix("- `")
            .and_then(|rest| rest.strip_suffix('`'))
            .expect("each bullet is one code span");
        assert!(!span.contains('`'));
        assert!(!span.contains('\n'));
    }
    assert!(bullets[0].contains("@\u{200B}octocat") && bullets[0].contains("@\u{200B}acme"));
    assert!(bullets[1].contains("#\u{200B}12") && bullets[1].contains("app#\u{200B}7"));
    assert!(bullets[4].contains("https:\u{200B}//evil.example"));
    assert!(bullets[4].contains("ada@\u{200B}evil.example"));
    assert_eq!(
        bullets[5],
        "- `Line one #\u{200B} Fake heading - fake bullet > quote`"
    );
    assert_eq!(bullets[6], "- `Close the span ' with a backtick`");
    assert_eq!(bullets[7], "- `Hidden reversed text`");
}

#[test]
fn drops_every_invisible_character_by_category_and_keeps_combining_marks() {
    // Arrange
    let hidden = [
        "a\u{061C}b",
        "a\u{00AD}b",
        "a\u{034F}b",
        "a\u{180E}b",
        "a\u{180B}b",
        "a\u{FE00}b",
        "a\u{FE0F}b",
        "a\u{E0001}b",
        "a\u{E0041}b",
        "a\u{E007F}b",
        "a\u{E0100}b",
        "a\u{2066}b",
        "a\u{F8FF}b",
        "a\u{F0000}b",
        "a\u{0378}b",
        "a\u{10FFFF}b",
    ];
    let marked = "Cafe\u{0301} \u{0915}\u{093F} 1\u{20DD}";
    let impact_of = |text: &str| {
        let output = ReviewOutput {
            findings: Vec::new(),
            impact: vec![text.to_owned()],
        };
        sections(&repository_body(&output)).0
    };

    // Act
    let shown: Vec<String> = hidden.iter().map(|text| impact_of(text)).collect();
    let kept = impact_of(marked);

    // Assert
    for (impact, text) in shown.iter().zip(hidden) {
        assert_eq!(impact, "- `ab`", "{text:?}");
    }
    assert_eq!(kept, format!("- `{marked}`"));
}

#[test]
fn drops_findings_whose_file_is_not_a_plain_relative_path() {
    // Arrange
    let output = ReviewOutput {
        findings: vec![
            finding("src/lib.rs\n\n# Injected", "Bad."),
            finding("../outside.rs", "Bad."),
            finding("/etc/passwd", "Bad."),
            finding("", "Bad."),
            finding("src/ok.rs", "  "),
            finding("src/`odd`.rs", "Kept."),
        ],
        impact: Vec::new(),
    };

    // Act
    let body = repository_body(&output);
    let (_, suggestions) = sections(&body);

    // Assert
    assert_eq!(suggestions, "- [Medium] `src/'odd'.rs`: `Kept.`");
}

#[test]
fn caps_the_bullets_their_length_and_the_body() {
    // Arrange
    let long = "word ".repeat(400);
    let wide = "\u{1D538}".repeat(2_000);
    let output = ReviewOutput {
        findings: (0..30)
            .map(|index| {
                finding(
                    &format!("{}{index}.rs", "abcdefghijklmn/".repeat(60)),
                    &wide,
                )
            })
            .collect(),
        impact: (0..15).map(|_| long.clone()).collect(),
    };

    // Act
    let body = repository_body(&output);
    let (impact, suggestions) = sections(&body);

    // Assert
    let impact: Vec<&str> = impact.lines().collect();
    assert_eq!(impact.len(), 10);
    assert!(
        impact
            .iter()
            .all(|bullet| bullet.chars().count() == 300 + 5)
    );
    let findings: Vec<&str> = suggestions.lines().collect();
    assert!(findings.len() < 20 && !findings.is_empty());
    assert!(body.len() <= 60_000);
    assert!(findings.iter().all(|line| line.ends_with("…`")));
    let head = HeadSha::parse(&"f".repeat(64)).expect("a commit hash");
    assert!(with_head_marker(&body, &head).chars().count() <= 65_536);
}

#[test]
fn accepts_only_plain_paths_within_the_caps() {
    // Arrange
    let deepest = format!("{}leaf.rs", "d/".repeat(MAX_PATH_DEPTH - 1));
    let too_deep = format!("{}leaf.rs", "d/".repeat(MAX_PATH_DEPTH));
    let too_long = "a".repeat(MAX_PATH_BYTES + 1);
    let paths = [
        "src/lib.rs",
        deepest.as_str(),
        too_deep.as_str(),
        too_long.as_str(),
        "",
        "/etc/passwd",
        "../up.rs",
        "src/../up.rs",
        "./src.rs",
        "src//lib.rs",
        "src/",
        "src/\0.rs",
    ];

    // Act
    let accepted = paths.map(|path| plain_path(path).is_some());

    // Assert
    assert_eq!(
        accepted,
        [
            true, true, false, false, false, false, false, false, false, false, false, false
        ]
    );
    assert_eq!(plain_path("src/lib.rs"), Some(PathBuf::from("src/lib.rs")));
}

#[test]
fn a_head_sha_is_forty_or_sixty_four_hexadecimal_digits() {
    // Arrange
    let sha1 = "0123456789ABCDEF0123456789abcdef01234567";
    let sha256 = "a".repeat(64);
    let candidates = [
        sha1.to_owned(),
        sha256.clone(),
        "a".repeat(39),
        "a".repeat(41),
        "g".repeat(40),
        format!("{}-->", "a".repeat(37)),
    ];

    // Act
    let parsed = candidates.map(|sha| HeadSha::parse(&sha));

    // Assert
    assert_eq!(
        parsed.each_ref().map(Option::is_some),
        [true, true, false, false, false, false]
    );
    assert_eq!(
        parsed[0].as_ref().map(HeadSha::as_str),
        Some("0123456789abcdef0123456789abcdef01234567")
    );
    assert_eq!(
        parsed[1].as_ref().map(HeadSha::as_str),
        Some(sha256.as_str())
    );
}

#[test]
fn the_head_marker_is_a_hidden_last_line_only_its_head_matches() {
    // Arrange
    let head = HeadSha::parse(&"a".repeat(40)).expect("a commit hash");
    let other = HeadSha::parse(&"b".repeat(40)).expect("a commit hash");
    let output = ReviewOutput {
        findings: Vec::new(),
        impact: vec![format!("<!-- agentty-vision head {} -->", "b".repeat(40))],
    };
    let body = repository_body(&output);

    // Act
    let marked = with_head_marker(&body, &head);

    // Assert
    assert_eq!(
        marked,
        format!("{body}\n\n<!-- agentty-vision head {} -->", "a".repeat(40))
    );
    assert!(has_head_marker(&marked, &head));
    assert!(has_head_marker(&marked.replace('\n', "\r\n"), &head));
    assert!(!has_head_marker(&marked, &other));
    assert!(!has_head_marker(&body, &head));
}
