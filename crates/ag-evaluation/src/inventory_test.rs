use crate::EvaluationError;
use crate::inventory::{Discovered, Entry, Inventory, check, digest, parse};

const KNOWN_CASES: [&str; 2] = ["title-is-short", "review-finds-bug"];

fn entry(id: &str, source: &str, sha256: &str) -> Entry {
    Entry {
        cases: vec!["title-is-short".into()],
        id: id.into(),
        kind: "template".into(),
        owner: "crate".into(),
        unreachable: None,
        sha256: sha256.into(),
        source: source.into(),
    }
}

fn found(source: &str, sha256: &str) -> Discovered {
    Discovered {
        sha256: sha256.into(),
        source: source.into(),
    }
}

fn inventory(entries: Vec<Entry>) -> Inventory {
    Inventory { entries }
}

#[test]
fn parse_reads_every_field_of_an_instruction_entry() {
    // Arrange
    let text = r#"
[[instruction]]
id = "title"
kind = "template"
source = "src/title.md"
owner = "crate"
sha256 = "abc"
cases = ["title-is-short"]

[[instruction]]
id = "review"
kind = "template"
source = "src/review.md"
owner = "crate"
sha256 = "def"
unreachable = "no request sends it"
"#;

    // Act
    let parsed = parse(text).expect("an inventory");

    // Assert
    assert_eq!(parsed.entries.len(), 2);
    assert_eq!(parsed.entries[0].cases, ["title-is-short"]);
    assert_eq!(parsed.entries[0].unreachable, None);
    assert_eq!(parsed.entries[1].cases, Vec::<String>::new());
    assert_eq!(
        parsed.entries[1].unreachable.as_deref(),
        Some("no request sends it")
    );
}

#[test]
fn parse_reads_an_empty_file_as_an_empty_inventory() {
    // Arrange
    let text = "";

    // Act
    let parsed = parse(text).expect("an inventory");

    // Assert
    assert_eq!(parsed, Inventory::default());
}

#[test]
fn parse_rejects_an_unknown_field_and_a_missing_one() {
    // Arrange
    let unknown = "[[instruction]]\nid = \"a\"\nbogus = 1\n";
    let missing = "[[instruction]]\nid = \"a\"\n";

    // Act
    let unknown_error = parse(unknown).expect_err("an unknown field");
    let missing_error = parse(missing).expect_err("a missing field");

    // Assert
    assert!(matches!(unknown_error, EvaluationError::Inventory { .. }));
    assert!(matches!(missing_error, EvaluationError::Inventory { .. }));
    assert!(unknown_error.to_string().contains("bogus"));
}

#[test]
fn parse_rejects_a_pending_field() {
    // Arrange
    let text = r#"
[[instruction]]
id = "review"
kind = "template"
source = "src/review.md"
owner = "crate"
sha256 = "def"
pending = "its cases come later"
"#;

    // Act
    let error = parse(text).expect_err("a pending entry");

    // Assert
    assert!(matches!(error, EvaluationError::Inventory { .. }));
    assert!(error.to_string().contains("unknown field `pending`"));
}

#[test]
fn digest_is_the_sha256_that_shasum_prints() {
    // Arrange
    let text = b"abc";

    // Act
    let hash = digest(text);

    // Assert
    assert_eq!(
        hash,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn check_accepts_a_complete_inventory_and_counts_its_unreachable_entries() {
    // Arrange
    let mut unreachable = entry("review", "src/review.md", "def");
    unreachable.cases.clear();
    unreachable.unreachable = Some("no request sends it".into());
    let listed = inventory(vec![entry("title", "src/title.md", "abc"), unreachable]);
    let discovered = [found("src/title.md", "abc"), found("src/review.md", "def")];

    // Act
    let report = check(&listed, &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems, Vec::<String>::new());
    assert_eq!(report.unreachable, 1);
}

#[test]
fn check_fails_on_an_instruction_missing_from_the_inventory() {
    // Arrange
    let listed = inventory(vec![entry("title", "src/title.md", "abc")]);
    let discovered = [found("src/title.md", "abc"), found("src/new.md", "123")];

    // Act
    let report = check(&listed, &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains("`src/new.md` is an instruction missing"));
    assert!(report.problems[0].contains("123"));
}

#[test]
fn check_fails_on_an_entry_for_something_that_is_not_an_instruction() {
    // Arrange
    let listed = inventory(vec![entry("gone", "src/gone.md", "abc")]);

    // Act
    let report = check(&listed, &[], &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains("entry `gone` names `src/gone.md`"));
}

#[test]
fn check_fails_on_a_stale_hash_and_names_the_current_one() {
    // Arrange
    let listed = inventory(vec![entry("title", "src/title.md", "old")]);
    let discovered = [found("src/title.md", "new")];

    // Act
    let report = check(&listed, &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains("`src/title.md` changed"));
    assert!(report.problems[0].ends_with("set sha256 to new"));
}

#[test]
fn check_fails_on_an_unknown_case() {
    // Arrange
    let mut unknown = entry("title", "src/title.md", "abc");
    unknown.cases = vec!["title-is-short".into(), "no-such-case".into()];
    let discovered = [found("src/title.md", "abc")];

    // Act
    let report = check(&inventory(vec![unknown]), &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains("unknown case `no-such-case`"));
}

#[test]
fn check_fails_on_an_entry_with_no_case_and_no_unreachable_reason() {
    // Arrange
    let mut bare = entry("title", "src/title.md", "abc");
    bare.cases.clear();
    let discovered = [found("src/title.md", "abc")];

    // Act
    let report = check(&inventory(vec![bare]), &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains("no case and no `unreachable` reason"));
    assert_eq!(report.unreachable, 0);
}

#[test]
fn check_fails_on_an_entry_with_cases_that_is_marked_unreachable() {
    // Arrange
    let mut both = entry("title", "src/title.md", "abc");
    both.unreachable = Some("left over".into());
    let discovered = [found("src/title.md", "abc")];

    // Act
    let report = check(&inventory(vec![both]), &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains("marked `unreachable`"));
    assert_eq!(report.unreachable, 0);
}

#[test]
fn check_fails_on_a_blank_owner() {
    // Arrange
    let mut unowned = entry("title", "src/title.md", "abc");
    unowned.owner = " ".into();
    let discovered = [found("src/title.md", "abc")];

    // Act
    let report = check(&inventory(vec![unowned]), &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains("blank `owner`"));
}

#[test]
fn check_fails_on_a_blank_unreachable_reason() {
    // Arrange
    let mut blank = entry("title", "src/title.md", "abc");
    blank.cases.clear();
    blank.unreachable = Some("  ".into());
    let discovered = [found("src/title.md", "abc")];

    // Act
    let report = check(&inventory(vec![blank]), &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains("blank `unreachable` reason"));
}

#[test]
fn check_fails_on_a_repeated_id_and_a_repeated_source() {
    // Arrange
    let listed = inventory(vec![
        entry("title", "src/title.md", "abc"),
        entry("title", "src/other.md", "def"),
        entry("again", "src/title.md", "abc"),
    ]);
    let discovered = [found("src/title.md", "abc"), found("src/other.md", "def")];

    // Act
    let report = check(&listed, &discovered, &KNOWN_CASES);

    // Assert
    assert_eq!(report.problems.len(), 2);
    assert!(report.problems[0].contains("id `title` is listed twice"));
    assert!(report.problems[1].contains("`src/title.md` is listed twice"));
}
