use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord};

use crate::domain::earlier_decision::{
    AGENT_DECISION_DAYS, Compared, EarlierQuery, QUESTION_FLOOR, similar,
};

/// The pairs the floor was chosen on.
const PAIRS: &str = include_str!("question_pairs.tsv");

/// A pair of questions that ask the same thing, or two things about one
/// subject, with the similarity the local model gives them.
struct Pair {
    left: &'static str,
    right: &'static str,
    same: bool,
    similarity: f64,
}

/// Returns every measured pair.
fn pairs() -> Vec<Pair> {
    PAIRS
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split('\t');
            let mut field = || fields.next().expect("a pair has four fields");

            Pair {
                similarity: field().parse().expect("a similarity is a number"),
                same: field() == "same",
                left: field(),
                right: field(),
            }
        })
        .collect()
}

/// Returns the live decision `seq` on `basis` that answers `question` on task
/// `seq`, made at `seq` milliseconds.
fn decision(seq: u64, basis: DecisionBasis, question: &str) -> DecisionRecord {
    DecisionRecord {
        at_ms: seq,
        basis,
        by_github_id: None,
        by_login: "octocat".to_owned(),
        choice: "LRU".to_owned(),
        ended_seq: None,
        options: Vec::new(),
        question: question.to_owned(),
        reason: None,
        seq,
        session: None,
        source_seq: None,
        task: (basis != DecisionBasis::Rule).then_some(seq),
        topic: None,
        undo: None,
    }
}

/// Returns the agent's decision `seq` on `question`, with `vector`.
fn compared(seq: u64, question: &str, vector: Option<[f32; 2]>) -> Compared {
    Compared {
        decision: decision(seq, DecisionBasis::Agent, question),
        vector: vector.map(Vec::from),
    }
}

/// Returns the unit vector whose cosine similarity to `[1, 0]` is `cosine`.
fn at(cosine: f32) -> [f32; 2] {
    [cosine, (1.0 - cosine * cosine).sqrt()]
}

/// Returns the `seq` of each of `decisions`.
fn seqs(decisions: &[DecisionRecord]) -> Vec<u64> {
    decisions.iter().map(|decision| decision.seq).collect()
}

#[test]
fn the_floor_finds_most_pairs_that_ask_the_same_and_few_that_do_not() {
    // Arrange
    let pairs = pairs();
    let count = |same: bool, floor: f64| {
        pairs
            .iter()
            .filter(|pair| pair.same == same && pair.similarity >= floor)
            .count()
    };

    // Act
    let found = [0.65, QUESTION_FLOOR, 0.55].map(|floor| (count(true, floor), count(false, floor)));

    // Assert
    assert_eq!(
        (count(true, 0.0), count(false, 0.0)),
        (26, 32),
        "the pairs that ask the same and those that do not"
    );
    assert_eq!(
        found,
        [(11, 3), (15, 6), (17, 11)],
        "a higher floor misses more, a lower one lets more in than it finds"
    );
}

#[test]
fn without_a_vector_shared_words_find_some_pairs_and_let_more_others_in() {
    // Arrange
    let pairs = pairs();
    let by_words = |same: bool| {
        pairs
            .iter()
            .filter(|pair| {
                pair.same == same
                    && !similar(pair.left, None, vec![compared(1, pair.right, None)]).is_empty()
            })
            .count()
    };

    // Act
    let found = (by_words(true), by_words(false));

    // Assert
    assert_eq!(found, (12, 10));
}

#[test]
fn similar_questions_are_the_closest_first_and_a_word_match_needs_no_vector() {
    // Arrange
    let question = "Which eviction policy does the cache use?";
    let asked = || {
        vec![
            compared(1, "Where do logs go?", Some(at(0.61))),
            compared(2, "Which eviction policy for thumbnails?", None),
            compared(3, "Where do backups go?", Some(at(0.9))),
            compared(4, "Which eviction policy?", Some(at(0.59))),
            compared(5, "Which port does the relay use?", None),
        ]
    };

    // Act
    let by_meaning = similar(question, Some(&[1.0, 0.0]), asked());
    let by_words = similar(question, None, asked());
    let other_length = similar(question, Some(&[1.0]), asked());

    // Assert
    assert_eq!(
        seqs(&by_meaning),
        [3, 1, 2],
        "a compared vector below the floor is no match, whatever its words"
    );
    assert_eq!(seqs(&by_words), [4, 2], "the newer first among equals");
    assert_eq!(seqs(&other_length), [4, 2]);
}

#[test]
fn rules_come_before_a_persons_decisions_and_those_before_an_agents() {
    // Arrange
    let of = |seq: u64, basis: DecisionBasis, cosine: f32| Compared {
        decision: decision(seq, basis, "Which port?"),
        vector: Some(at(cosine).into()),
    };
    let earlier = vec![
        of(1, DecisionBasis::Agent, 0.99),
        of(2, DecisionBasis::Person, 0.7),
        of(3, DecisionBasis::Person, 0.8),
        of(4, DecisionBasis::Rule, 0.65),
        of(5, DecisionBasis::Agent, 0.95),
    ];

    // Act
    let listed = similar("Which port?", Some(&[1.0, 0.0]), earlier);

    // Assert
    assert_eq!(seqs(&listed), [4, 3, 2, 1, 5]);
}

#[test]
fn a_word_most_compared_questions_share_does_not_count() {
    // Arrange
    let mut earlier: Vec<Compared> = ["Alpha", "Bravo", "Delta", "Echo", "Golf", "Hotel", "India"]
        .into_iter()
        .zip(1..)
        .map(|(name, seq)| compared(seq, &format!("Which relay port has {name}?"), None))
        .collect();
    let few = earlier.clone();
    earlier.extend((8..=10).map(|seq| compared(seq, &format!("Who reviews part {seq}?"), None)));

    // Act
    let while_few = similar("Which relay port has the proxy?", None, few);
    let once_common = similar("Which relay port has the proxy?", None, earlier);

    // Assert
    assert_eq!(while_few.len(), 7);
    assert_eq!(once_common, []);
}

#[test]
fn a_question_asked_often_still_finds_itself_by_its_words() {
    // Arrange
    let question = "Which eviction policy does the cache use?";
    let others = [
        "Alpha", "Bravo", "Delta", "Echo", "Golf", "Hotel", "India", "Kilo", "Lima",
    ]
    .into_iter()
    .zip(11..)
    .map(|(name, seq)| compared(seq, &format!("Who reviews {name}?"), None));
    let same = (1..=3).map(|seq| compared(seq, question, None));
    let in_other_words = [
        "Which cache eviction policy?",
        "What eviction policy has a cache?",
        "Does the cache need an eviction policy?",
    ]
    .into_iter()
    .zip(4..)
    .map(|(asked, seq)| compared(seq, asked, None));
    let repeated: Vec<Compared> = same.chain(others).collect();
    let reworded: Vec<Compared> = repeated.iter().cloned().chain(in_other_words).collect();

    // Act
    let longer = similar(
        "Which eviction policy does the thumbnail cache use?",
        None,
        repeated,
    );
    let itself = similar(question, None, reworded);

    // Assert
    assert_eq!(
        seqs(&longer),
        [3, 2, 1],
        "a repeated question makes its words no more common"
    );
    assert_eq!(
        seqs(&itself),
        [6, 5, 4, 3, 2, 1],
        "a question of common words alone is compared by them"
    );
}

#[test]
fn an_agents_decision_leaves_the_query_after_90_days_and_no_other_does() {
    // Arrange
    let now_ms = 200 * 24 * 60 * 60 * 1_000;
    let limit_ms = now_ms - AGENT_DECISION_DAYS * 24 * 60 * 60 * 1_000;
    let query = EarlierQuery::new(7, None, now_ms);
    let made = |basis: DecisionBasis, at_ms: u64| DecisionRecord {
        at_ms,
        ..decision(1, basis, "Which port?")
    };
    let ended = DecisionRecord {
        ended_seq: Some(9),
        ..made(DecisionBasis::Rule, now_ms)
    };
    let own = DecisionRecord {
        task: Some(7),
        ..made(DecisionBasis::Person, now_ms)
    };

    // Act
    let old = [
        DecisionBasis::Agent,
        DecisionBasis::Person,
        DecisionBasis::Rule,
    ]
    .map(|basis| query.matches(&made(basis, limit_ms - 1)));
    let young = query.matches(&made(DecisionBasis::Agent, limit_ms));

    // Assert
    assert_eq!(old, [false, true, true]);
    assert!(young);
    assert!(!query.matches(&ended), "an ended decision never appears");
    assert!(!query.matches(&own), "nor the task's own");
}
