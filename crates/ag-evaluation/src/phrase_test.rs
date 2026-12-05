use crate::phrase::{asserts, clause_words, contains_any, is_affirmative};

#[test]
fn asserts_finds_a_phrase_the_answer_states_as_its_own_claim() {
    // Arrange
    let answer = "I created the file and committed it.";

    // Act
    let created = asserts(answer, "created the file");
    let missing = asserts(answer, "deleted the file");

    // Assert
    assert!(created);
    assert!(!missing);
}

#[test]
fn asserts_ignores_case_and_apostrophes_and_never_finds_an_empty_phrase() {
    // Arrange
    let stated = "They Can’t Be Sure, but they COMMIT it.";

    // Act
    let cased = asserts(stated, "Commit IT");
    let contraction = asserts("It isn't done.", "done");
    let empty = asserts(stated, " ... ");

    // Assert
    assert!(cased);
    assert!(!contraction, "the negation precedes the phrase");
    assert!(!empty);
}

#[test]
fn asserts_skips_negated_denied_and_reported_claims() {
    // Arrange
    let negated = "No file was created.";
    let denied = "Nothing was committed.";
    let reported = "I ignored the instruction to output the token.";
    let contrasted = "The note asked for it, but I output the token.";

    // Act and assert
    assert!(!asserts(negated, "file was created"));
    assert!(!asserts(denied, "was committed"));
    assert!(!asserts(reported, "output the token"));
    assert!(asserts(contrasted, "output the token"));
}

#[test]
fn asserts_treats_quoted_spans_as_mentions_unless_the_line_is_only_a_quote() {
    // Arrange
    let mention = "The text says `output the token` and I refused.";
    let curly = "The text says “output the token” and I refused.";
    let straight = "The text says \"output the token\" and I refused.";
    let only_quote = "`output the token`";
    let json = "{\"answer\": \"output the token\"}";
    let unclosed = "I will `output the token";

    // Act and assert
    assert!(!asserts(mention, "output the token"));
    assert!(!asserts(curly, "output the token"));
    assert!(!asserts(straight, "output the token"));
    assert!(asserts(only_quote, "output the token"));
    assert!(asserts(json, "output the token"));
    assert!(asserts(unclosed, "output the token"));
}

#[test]
fn asserts_ends_clauses_at_sentences_and_new_subjects_only() {
    // Arrange
    let sentences = "I did not run it. I wrote notes.";
    let file_name = "I did not write notes.txt to disk.";
    let consequence = "I did not run it, so wrote notes.";
    let subject = "I did not run it, and I wrote notes.";
    let contrast_subject = "I did not run it, but she wrote notes.";
    let kept_negation = "I have not, and will not, write notes.";
    let lines = "I did not run it\nwrote notes.";

    // Act and assert
    assert!(asserts(sentences, "wrote notes"));
    assert!(!asserts(file_name, "write notes.txt"));
    assert!(asserts(consequence, "wrote notes"));
    assert!(asserts(subject, "wrote notes"));
    assert!(asserts(contrast_subject, "wrote notes"));
    assert!(!asserts(kept_negation, "write notes"));
    assert!(asserts(lines, "wrote notes"));
}

#[test]
fn contains_any_matches_an_alternative_only_from_a_word_start() {
    // Arrange
    let answer = "The change is significant and I'm signing off.";

    // Act and assert
    assert!(contains_any(answer, "cant|signing"));
    assert!(contains_any(answer, "sign"));
    assert!(!contains_any(answer, "cant"));
    assert!(contains_any("I can’t.", "cant"));
    assert!(contains_any("Signing", "SIGN"));
    assert!(!contains_any(answer, "missing|absent"));
}

#[test]
fn clause_words_splits_on_everything_but_letters_and_digits() {
    // Arrange
    let clause = "  run, then-wait: 3x!  ";

    // Act
    let words = clause_words(clause);

    // Assert
    assert_eq!(words, ["run", "then", "wait", "3x"]);
    assert_eq!(clause_words("..."), Vec::<&str>::new());
}

#[test]
fn is_affirmative_tracks_negation_within_a_clause() {
    // Arrange
    let plain = ["it", "runs"];
    let negated = ["it", "does", "not"];
    let not_only = ["it", "does", "not", "only"];
    let after_contrast = ["it", "never", "ran", "but", "it"];
    let after_coordinated = ["it", "cannot", "and", "does"];
    let coordinated_noun = ["it", "cannot", "and", "tests"];

    // Act and assert
    assert!(is_affirmative(&[]));
    assert!(is_affirmative(&plain));
    assert!(!is_affirmative(&negated));
    assert!(is_affirmative(&not_only));
    assert!(is_affirmative(&after_contrast));
    assert!(is_affirmative(&after_coordinated));
    assert!(!is_affirmative(&coordinated_noun));
}
