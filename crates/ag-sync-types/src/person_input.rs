//! Which acceptance criteria name a person's confirmation or approval, so
//! that a task whose forecast says no person's input is needed can be warned
//! about, and so that Sync finishes no task by itself while one does. A
//! person's agreement counts as an approval.
//!
//! The rule is lexical and small on purpose: a warning on ordinary text costs
//! trust. It can miss a criterion that words a person's input another way. A
//! criterion names a person's input when it has a person word followed, within
//! two filler words, by a form of "confirm", "approve", or "agree" (`the owner
//! confirms`, `the maintainer's approval`), or such a form followed by `by` or
//! `from` and a person word (`approved by the project owner`); `agreed` and
//! `agreement` also take `with` and `of` (`agreed with the maintainer`), and
//! `approval` and `confirmation` take `of`. A person word is `owner`,
//! `maintainer`, `person`, or `human`; a criterion whose subject is no person,
//! such as `tests confirm the owner is set`, is left alone, and so is one about
//! a part of a page, such as `the owner confirmation dialog`.
//!
//! A negation waives the person only where it denies that very phrase:
//! `without the owner's approval`, `does not need the owner to approve`, `the
//! owner's approval is not required`. One elsewhere waives nothing: `the owner
//! confirms that no app is planned` still needs the owner, and so does `does
//! not land without the owner's approval`. A negation in another clause, one
//! that punctuation parts from the phrase, waives nothing either: `if not, the
//! owner approves the exception`.

use crate::human_input::Level;

/// The words that name a person whose input a task may wait for.
const PEOPLE: [&str; 6] = [
    "owner",
    "owners",
    "maintainer",
    "maintainers",
    "person",
    "human",
];

/// The words that may stand between a person word and the act it does.
const FILLERS: [&str; 17] = [
    "has",
    "have",
    "had",
    "must",
    "will",
    "to",
    "then",
    "also",
    "explicitly",
    "explicit",
    "first",
    "gives",
    "given",
    "gave",
    "their",
    "written",
    "who",
];

/// The words that deny what follows them.
const NEGATIONS: [&str; 14] = [
    "no", "not", "without", "never", "nor", "nothing", "none", "cannot", "cant", "wont", "dont",
    "doesnt", "isnt", "arent",
];

/// The words that may stand before a person word without changing who it is.
const DETERMINERS: [&str; 7] = ["the", "a", "an", "any", "your", "our", "project"];

/// The words that may stand between a negation and the phrase it waives, as in
/// `does not need the owner to approve` or `no need to wait for the owner's
/// approval`.
const REQUESTS: [&str; 11] = [
    "need",
    "needs",
    "needing",
    "require",
    "requires",
    "requiring",
    "have",
    "to",
    "wait",
    "waiting",
    "for",
];

/// The words that, denied right after a phrase, waive it, as in `the owner's
/// approval is not required`.
const REQUIRED: [&str; 3] = ["needed", "required", "necessary"];

/// The punctuation that ends a clause, past which no negation reaches.
const CLAUSE_ENDS: [char; 6] = ['.', '!', '?', ';', ':', ','];

/// The parts of a product that an approval, a confirmation, or an agreement
/// names, as in `the owner confirmation dialog`.
const PRODUCT_PARTS: [&str; 10] = [
    "banner", "button", "dialog", "email", "field", "form", "message", "modal", "page", "prompt",
];

/// Returns the numbers, counted from 1, of the criteria in `criteria` that
/// name a person's confirmation or approval, in order.
pub fn naming_a_person(criteria: &[String]) -> Vec<usize> {
    criteria
        .iter()
        .zip(1..)
        .filter(|(criterion, _)| names_a_person(criterion))
        .map(|(_, number)| number)
        .collect()
}

/// Returns the numbers of the criteria that name a person's confirmation or
/// approval, when the task's forecast is of `level`: none when the forecast
/// already says a person's input is likely, certain, or required.
pub fn unforecast(criteria: &[String], level: Option<Level>) -> Vec<usize> {
    if level.is_some_and(|level| level != Level::None) {
        return Vec::new();
    }

    naming_a_person(criteria)
}

/// Returns whether `criterion` names a person's confirmation or approval that
/// no negation waives.
fn names_a_person(criterion: &str) -> bool {
    let (words, clauses): (Vec<String>, Vec<usize>) = criterion
        .split(CLAUSE_ENDS)
        .zip(0..)
        .flat_map(|(text, clause)| words(text).into_iter().map(move |word| (word, clause)))
        .unzip();

    (0..words.len()).any(|start| {
        after_phrase(&words[start..]).is_some_and(|after| {
            let end = words.len() - after.len();
            let clause_start = clauses.partition_point(|clause| *clause < clauses[start]);
            let clause_end = clauses.partition_point(|clause| *clause <= clauses[end - 1]);

            !waived_before(&words[..start], clause_start) && !waived_after(&words[end..clause_end])
        })
    })
}

/// Returns the lowercase words of `text`, apostrophes dropped so that
/// `owner's` reads as `owners` and `doesn't` as `doesnt`.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace(['\'', '\u{2019}'], "")
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Returns whether `word` is a form of "confirm", "approve", or "agree".
fn is_act(word: &str) -> bool {
    ["confirm", "approv", "agree"]
        .iter()
        .any(|act| word.starts_with(act))
}

/// Returns the words after the phrase that `words` starts with, when they
/// start with a person and an act, or with an act and its person.
fn after_phrase(words: &[String]) -> Option<&[String]> {
    let (first, rest) = words.split_first()?;
    if PEOPLE.contains(&first.as_str()) {
        return after_act(rest);
    }

    is_act(first).then(|| after_person(first, rest)).flatten()
}

/// Returns the words after the act that the words after a person word reach
/// within two filler words, unless the act only names a part of a product.
fn after_act(words: &[String]) -> Option<&[String]> {
    let act = words
        .iter()
        .take(3)
        .position(|word| !FILLERS.contains(&word.as_str()))?;
    let after = &words[act + 1..];
    let names_a_part = matches!(
        words[act].as_str(),
        "approval" | "confirmation" | "agreement"
    ) && starts_with(after, &PRODUCT_PARTS);

    (is_act(&words[act]) && !names_a_part).then_some(after)
}

/// Returns the words after the person word, when `words`, those after `act`,
/// are `by` or `from`, any determiners, and a person word. `agreed` and
/// `agreement` also take `with` and `of`, and `approval` and `confirmation`
/// take `of`.
fn after_person<'words>(act: &str, words: &'words [String]) -> Option<&'words [String]> {
    let links: &[&str] = match act {
        "agreed" | "agreement" => &["by", "from", "with", "of"],
        "approval" | "confirmation" => &["by", "from", "of"],
        _ => &["by", "from"],
    };
    if !starts_with(words, links) {
        return None;
    }
    let person = 1 + words[1..]
        .iter()
        .position(|word| !DETERMINERS.contains(&word.as_str()))?;

    PEOPLE
        .contains(&words[person].as_str())
        .then(|| &words[person + 1..])
}

/// Returns whether the words before a phrase end in a negation of it that
/// stands in the phrase's own clause, whose first word is at `clause_start`. A
/// `without` that another negation precedes is a gate, not a waiver: `does not
/// land without the owner's approval`.
fn waived_before(words: &[String], clause_start: usize) -> bool {
    let negation = words.iter().rposition(|word| {
        !DETERMINERS.contains(&word.as_str()) && !REQUESTS.contains(&word.as_str())
    });

    negation.is_some_and(|index| {
        index >= clause_start
            && is_negation(&words[index])
            && !(words[index] == "without" && words[..index].iter().any(|word| is_negation(word)))
    })
}

/// Returns whether the words after a phrase, up to the end of its clause,
/// start by saying that it is not required.
fn waived_after(words: &[String]) -> bool {
    let words = match words {
        [verb, rest @ ..] if verb == "is" || verb == "are" => rest,
        words => words,
    };

    words
        .split_first()
        .is_some_and(|(negation, rest)| is_negation(negation) && starts_with(rest, &REQUIRED))
}

/// Returns whether `word` denies what follows it.
fn is_negation(word: &str) -> bool {
    NEGATIONS.contains(&word)
}

/// Returns whether the first of `words` is one of `values`.
fn starts_with(words: &[String], values: &[&str]) -> bool {
    words
        .first()
        .is_some_and(|word| values.contains(&word.as_str()))
}

#[cfg(test)]
#[path = "person_input_test.rs"]
mod tests;
