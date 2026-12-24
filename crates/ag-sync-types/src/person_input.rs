//! Which acceptance criteria name a person's confirmation or approval, so
//! that a task whose forecast says no person's input is needed can be warned
//! about, and so that Sync finishes no task by itself while one does. A
//! person's agreement counts as an approval. [`Steps`] holds what else a
//! person does for a task, which its own change cannot finish.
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
//!
//! A criterion names a person's step when a person does one of a few acts, such
//! as `the owner manually runs a migration`, `once a maintainer has applied the
//! stack`, `the job needs the owner to dispatch it`, or `the stack is applied
//! by the owner`. The person must start the clause, or follow `and`, `but`,
//! `after`, `once`, or `until`, or a phrase that opens the clause, such as
//! `after the deploy` or `in production`. So what the product does for a
//! person, what they may do in it, and what they did to something the criterion
//! only mentions are left alone: `when the owner deletes a project`, `only the
//! owner sets it`, `the owner can enable it`, `a key the owner deleted`, `a
//! person deleted from the project`. A wait that is denied is left alone too:
//! `does not wait until the owner runs it`.
//!
//! The acts that a product offers as well, such as deleting or enabling, are
//! left alone in two more cases: on no one thing, such as `the owner sets a
//! schedule`, and right after `after`, `once`, or `until`, where a criterion
//! describes what the product does next, such as `after the owner deletes the
//! project, its page is gone`.

use crate::human_input::{Forecast, Kind, Level, When, needs_person};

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

/// An act, as its base form, its third person, its past, and its participle.
type Act = [&'static str; 4];

/// The acts that operate a deployment, which a person does outside the
/// product.
const OPERATIONS: [Act; 7] = [
    ["apply", "applies", "applied", "applied"],
    ["deploy", "deploys", "deployed", "deployed"],
    ["dispatch", "dispatches", "dispatched", "dispatched"],
    ["publish", "publishes", "published", "published"],
    ["rotate", "rotates", "rotated", "rotated"],
    ["run", "runs", "ran", "run"],
    ["trigger", "triggers", "triggered", "triggered"],
];

/// The acts that a person also does in a product, so that a criterion may
/// only describe what follows them.
const SETTINGS: [Act; 8] = [
    ["click", "clicks", "clicked", "clicked"],
    ["delete", "deletes", "deleted", "deleted"],
    ["disable", "disables", "disabled", "disabled"],
    ["enable", "enables", "enabled", "enabled"],
    ["press", "presses", "pressed", "pressed"],
    ["set", "sets", "set", "set"],
    ["turn", "turns", "turned", "turned"],
    ["upload", "uploads", "uploaded", "uploaded"],
];

/// The words that part a clause in two, of which the second may start with a
/// person of its own.
const CONNECTORS: [&str; 5] = ["after", "and", "but", "once", "until"];

/// The [`CONNECTORS`] before what the rest of the clause waits for.
const WAITS: [&str; 3] = ["after", "once", "until"];

/// The words that make a clause a case the product handles.
const CONDITIONS: [&str; 6] = ["if", "unless", "when", "whenever", "where", "while"];

/// The words that make an act one that is possible, or that only tells which
/// person or thing is meant.
const DESCRIPTIONS: [&str; 5] = ["can", "may", "that", "which", "who"];

/// The words that ask for what a person must do, as in `the job needs the
/// owner to run it`.
const DEMANDS: [&str; 4] = ["need", "needs", "require", "requires"];

/// The words that ask for it with a `for`, as in `the job waits for the owner
/// to run it`. A `for` after any other word asks nothing: `a button for the
/// owner to run it`.
const DEMANDS_FOR: [&str; 3] = ["wait", "waiting", "waits"];

/// The words that start an object of no one thing, as in `the owner sets a
/// schedule`.
const INDEFINITE: [&str; 5] = ["a", "an", "any", "each", "every"];

/// The words that start an object of one thing.
const DEFINITE: [&str; 7] = ["all", "both", "it", "its", "that", "the", "this"];

/// The words that, with those after them, may open a clause before the person
/// who acts in it, as in `in production the owner runs the migration`. The
/// [`WAITS`] may as well.
const OPENERS: [&str; 9] = [
    "at",
    "before",
    "during",
    "following",
    "for",
    "in",
    "on",
    "to",
    "upon",
];

/// The words that put a person's act in an order and may stand before the
/// person.
const ORDER: [&str; 6] = ["afterwards", "finally", "first", "later", "next", "then"];

/// The words that ask a person for the act whose base form follows them.
const MODALS: [&str; 4] = ["must", "shall", "should", "will"];

/// The words that let a person act, so that the act is one the product offers.
const OFFERS: [&str; 4] = ["help", "helps", "let", "lets"];

/// The words that never follow an act that has an object, so that the act only
/// tells which thing or person is meant, as in `a person deleted from the
/// project`.
const NO_OBJECT: [&str; 15] = [
    "are", "at", "by", "can", "cannot", "from", "has", "have", "in", "is", "may", "must", "was",
    "were", "will",
];

/// The words that, before one of the [`WAITS`] and denied, wait for nothing,
/// as in `does not wait until the owner runs it`.
const HOLDS: [&str; 7] = [
    "block", "blocked", "blocks", "held", "wait", "waiting", "waits",
];

/// What a task leaves for a person to do, so that its own change cannot
/// finish it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Steps {
    /// The numbers, counted from 1, of the criteria in which a person performs
    /// an act.
    pub criteria: Vec<usize>,
    /// Whether the forecast is a manual action due after the work starts.
    pub forecast: bool,
}

impl Steps {
    /// Returns what a task with `criteria` and `forecast` leaves for a person
    /// to do: nothing for a task that is itself the person's step, whose
    /// forecast is a manual action due before it starts.
    pub fn new(criteria: &[String], forecast: Option<&Forecast>) -> Self {
        let manual_action = forecast.filter(|forecast| {
            forecast.level != Level::None && forecast.kind == Some(Kind::ManualAction)
        });
        if manual_action.is_some_and(|forecast| forecast.when == Some(When::BeforeStart)) {
            return Self::default();
        }

        Self {
            criteria: numbered(criteria, names_a_step),
            forecast: manual_action.is_some(),
        }
    }

    /// Returns whether the task leaves a person nothing to do.
    pub fn is_empty(&self) -> bool {
        self.criteria.is_empty() && !self.forecast
    }
}

/// What a task's acceptance criteria and forecast ask of a person that its
/// filing should have said or split off.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Findings {
    /// What the task leaves for a person to do.
    pub steps: Steps,
    /// The numbers of the criteria that [`unforecast`] picks, without those
    /// that `steps` holds.
    pub unforecast: Vec<usize>,
}

impl Findings {
    /// Returns what `criteria` and `forecast` ask of a person. A criterion
    /// that both rules pick is a step.
    pub fn new(criteria: &[String], forecast: Option<&Forecast>) -> Self {
        let steps = Steps::new(criteria, forecast);
        let mut unforecast = unforecast(criteria, forecast);
        unforecast.retain(|number| !steps.criteria.contains(number));

        Self { steps, unforecast }
    }
}

/// Returns the numbers, counted from 1, of the criteria in `criteria` that
/// name a person's confirmation or approval, in order.
pub fn naming_a_person(criteria: &[String]) -> Vec<usize> {
    numbered(criteria, names_a_person)
}

/// Returns the numbers of the criteria that name a person's confirmation or
/// approval, when the task's `forecast` leaves them to no person: none when
/// [`needs_person`] says that only a person answers it. An agent may decide a
/// `likely` or `certain` decision or approval, so such a forecast asks no
/// person for certain.
pub fn unforecast(criteria: &[String], forecast: Option<&Forecast>) -> Vec<usize> {
    if forecast.is_some_and(|forecast| needs_person(forecast.level, forecast.kind, forecast.topic))
    {
        return Vec::new();
    }

    naming_a_person(criteria)
}

/// Returns the numbers, counted from 1, of the criteria that `picks` picks, in
/// order.
fn numbered(criteria: &[String], picks: impl Fn(&str) -> bool) -> Vec<usize> {
    criteria
        .iter()
        .zip(1..)
        .filter(|(criterion, _)| picks(criterion))
        .map(|(_, number)| number)
        .collect()
}

/// Returns whether `criterion` names a person's confirmation or approval that
/// no negation waives.
fn names_a_person(criterion: &str) -> bool {
    let (words, clauses) = clause_words(criterion);

    (0..words.len()).any(|start| {
        after_phrase(&words[start..]).is_some_and(|after| {
            let end = words.len() - after.len();
            let clause_start = clauses.partition_point(|clause| *clause < clauses[start]);
            let clause_end = clauses.partition_point(|clause| *clause <= clauses[end - 1]);

            !waived_before(&words[..start], clause_start) && !waived_after(&words[end..clause_end])
        })
    })
}

/// Returns whether a person performs an act in `criterion`.
fn names_a_step(criterion: &str) -> bool {
    // `the owner's run` names a run, not what the owner does, so the possessive
    // stays a word of its own between the two.
    let text = criterion
        .to_lowercase()
        .replace('\u{2019}', "'")
        .replace("'s ", " s ")
        .replace("' ", " s ");

    let (words, clauses) = clause_words(&text);

    (0..words.len()).any(|act| {
        let start = clauses.partition_point(|clause| *clause < clauses[act]);

        NamedAct::new(&words[start..], act - start).is_some_and(|act| act.is_step())
    })
}

/// An act that a criterion names, and the words around it.
struct NamedAct<'words> {
    /// The index in `words` of the act.
    at: usize,
    /// The index in `words` of the last of the [`CONNECTORS`] before the act.
    connector: Option<usize>,
    /// The forms of the act.
    forms: Act,
    /// Whether the act is one of the [`SETTINGS`].
    is_setting: bool,
    /// The words of the criterion from the start of the act's clause on.
    words: &'words [String],
}

impl<'words> NamedAct<'words> {
    /// Returns the act at `at` of `words`, which start with its clause, or
    /// `None` when that word is no act.
    fn new(words: &'words [String], at: usize) -> Option<Self> {
        let find = |acts: &[Act]| {
            acts.iter()
                .find(|forms| forms.contains(&words[at].as_str()))
                .copied()
        };
        let operation = find(&OPERATIONS);

        Some(Self {
            at,
            connector: words[..at]
                .iter()
                .rposition(|word| CONNECTORS.contains(&word.as_str())),
            forms: operation.or_else(|| find(&SETTINGS))?,
            is_setting: operation.is_none(),
            words,
        })
    }

    /// Returns whether a person performs the act.
    fn is_step(&self) -> bool {
        !contains_any(&self.words[..self.at], &CONDITIONS)
            && !contains_any(self.before(), &DESCRIPTIONS)
            && !waits_for_nothing(&self.words[..self.at])
            && (self.is_performed() || self.is_demanded() || self.is_done_by_a_person())
    }

    /// Returns the words between the connector, or the start of the clause, and
    /// the act.
    fn before(&self) -> &'words [String] {
        &self.words[self.connector.map_or(0, |index| index + 1)..self.at]
    }

    /// Returns the words after the act, in any clause.
    fn after(&self) -> &'words [String] {
        &self.words[self.at + 1..]
    }

    /// Returns whether the act follows one of the [`WAITS`].
    fn follows_a_wait(&self) -> bool {
        self.connector
            .is_some_and(|index| WAITS.contains(&self.words[index].as_str()))
    }

    /// Returns whether the act follows a person and an `and`, so that it is
    /// also that person's, as in `the owner and a maintainer run it`.
    fn follows_a_person(&self) -> bool {
        self.connector.is_some_and(|index| {
            self.words[index] == "and" && lead(&self.words[..index]).is_some_and(<[_]>::is_empty)
        })
    }

    /// Returns whether a person who starts the clause, or follows the phrase
    /// that opens it, performs the act, as in `the owner runs the migration`.
    fn is_performed(&self) -> bool {
        let before = self.before();
        let person = before.iter().rposition(|word| is_person(word));
        let helpers = &before[person.map_or(0, |index| index + 1)..];
        let Some(lead) = lead(&before[..before.len() - helpers.len()]) else {
            return false;
        };
        let after = self.after();
        if !(lead.is_empty() || self.is_opened_by(lead))
            || (self.is_setting && lead.is_empty() && self.follows_a_wait())
            || (self.is_setting && contains_any(lead, &PRODUCT_PARTS))
            || helpers.len() > 3
            || !helpers.iter().all(|word| is_helper(word))
            || after.first().is_some_and(|word| is_negation(word))
        {
            return false;
        }

        let act = self.words[self.at].as_str();
        let [base, third, past, participle] = self.forms;
        let has = contains_any(helpers, &["had", "has", "have"]);
        if contains_any(helpers, &["to"]) {
            return act == base && (has || contains_any(helpers, &["need", "needs"]));
        }
        if contains_any(helpers, &MODALS) {
            return act == base;
        }
        if has {
            return act == participle;
        }
        let is_plural =
            person.is_some_and(|index| before[index].ends_with('s')) || self.follows_a_person();
        let is_present = act == third || (act == base && is_plural);
        // `The owner set` may as well name a set, so a past that reads as the
        // base is no act.
        let is_past = act == past
            && past != base
            && !starts_with(after, &NO_OBJECT)
            && (lead.is_empty() || starts_with(after, &DEFINITE));

        is_past || (is_present && !(self.is_setting && is_of_no_one_thing(after)))
    }

    /// Returns whether `lead`, the words before the person, opens the clause,
    /// or ends a phrase that does, so that the person's act is what the clause
    /// is about. An act without an object is not: `on the page the keys the
    /// owner deletes are gone`.
    fn is_opened_by(&self, lead: &[String]) -> bool {
        let clause = self
            .words
            .iter()
            .position(|word| word != "and" && word != "but" && word != "then")
            .map_or(self.words, |index| &self.words[index..]);
        let is_opening = (lead.len() > 1 && starts_with(lead, &OPENERS))
            || (self.connector.is_some()
                && (starts_with(clause, &WAITS) || starts_with(clause, &OPENERS)));
        let after = self.after();

        is_opening
            && !after.is_empty()
            && !starts_with(after, &NO_OBJECT)
            && !contains_any(lead, &NEGATIONS)
            && !lead
                .last()
                .is_some_and(|word| OFFERS.contains(&word.as_str()))
    }

    /// Returns whether the clause asks a person for the act, as in `the job
    /// needs the owner to run it`.
    fn is_demanded(&self) -> bool {
        let Some((to, person)) = without_adverbs(self.before()).split_last() else {
            return false;
        };
        let Some(asked) = lead(person).filter(|_| to == "to") else {
            return false;
        };
        let is_asked = match asked {
            [.., verb, last] if last == "for" => DEMANDS_FOR.contains(&verb.as_str()),
            [.., verb] => DEMANDS.contains(&verb.as_str()),
            [] => false,
        };
        let is_offered = self.is_setting
            && (contains_any(asked, &PRODUCT_PARTS) || is_of_no_one_thing(self.after()));

        self.words[self.at] == self.forms[0]
            && is_asked
            && !is_offered
            && !contains_any(asked, &NEGATIONS)
    }

    /// Returns whether the act is one that a person did or does to what the
    /// clause names, as in `the stack is applied by the owner`.
    fn is_done_by_a_person(&self) -> bool {
        let before = without_adverbs(self.before());
        let is_passive = before.last().is_some_and(|word| {
            matches!(word.as_str(), "are" | "be" | "been" | "is" | "was" | "were")
        });
        let mut after = self.after().iter().skip_while(|word| is_adverb(word));
        let by_a_person = after.next().is_some_and(|word| word == "by")
            && after
                .find(|word| !DETERMINERS.contains(&word.as_str()))
                .is_some_and(|word| is_person(word));
        let is_offered = self.is_setting && (self.follows_a_wait() || is_of_no_one_thing(before));

        self.words[self.at] == self.forms[3]
            && is_passive
            && by_a_person
            && !is_offered
            && !contains_any(before, &NEGATIONS)
    }
}

/// Returns the words of `phrase` before the person it ends with, without their
/// determiners and words of [`ORDER`], or `None` when it ends with no person. A
/// person whom an `or` joins to another is one with them: `the owner or a
/// maintainer`.
fn lead(phrase: &[String]) -> Option<&[String]> {
    let (person, before) = phrase.split_last()?;
    let end = before
        .iter()
        .rposition(|word| !DETERMINERS.contains(&word.as_str()) && !ORDER.contains(&word.as_str()))
        .map_or(0, |index| index + 1);
    let before = &before[..end];
    if !is_person(person) {
        return None;
    }

    match before {
        [others @ .., or] if or == "or" => lead(others).or(Some(before)),
        _ => Some(before),
    }
}

/// Returns whether `words`, those before an act, deny a wait for it, as in
/// `does not wait until the owner runs it`. A second negation asks for the wait
/// again: `does not land without waiting until the owner runs it`.
fn waits_for_nothing(words: &[String]) -> bool {
    words.windows(2).zip(0..).any(|(pair, index)| {
        let negations = words[..index].iter().filter(|word| is_negation(word));

        HOLDS.contains(&pair[0].as_str())
            && WAITS.contains(&pair[1].as_str())
            && negations.count() % 2 == 1
    })
}

/// Returns `words` without the adverbs they end with.
fn without_adverbs(words: &[String]) -> &[String] {
    let end = words
        .iter()
        .rposition(|word| !is_adverb(word))
        .map_or(0, |index| index + 1);

    &words[..end]
}

/// Returns whether `word` may stand between a person and the act they do.
fn is_helper(word: &str) -> bool {
    FILLERS.contains(&word)
        || MODALS.contains(&word)
        || matches!(word, "need" | "needs")
        || is_adverb(word)
}

/// Returns whether `word` says how an act is done, as `manually` does.
fn is_adverb(word: &str) -> bool {
    word.ends_with("ly")
}

/// Returns whether `word` names a person whose input a task may wait for.
fn is_person(word: &str) -> bool {
    PEOPLE.contains(&word)
}

/// Returns whether the object that `words` start with is no one thing, but any
/// thing of its kind, as `a schedule` or `schedules` is.
fn is_of_no_one_thing(words: &[String]) -> bool {
    words.first().is_some_and(|word| {
        INDEFINITE.contains(&word.as_str())
            || (word.ends_with('s') && !matches!(word.as_str(), "its" | "this"))
    })
}

/// Returns whether any of `words` is one of `values`.
fn contains_any(words: &[String], values: &[&str]) -> bool {
    words.iter().any(|word| values.contains(&word.as_str()))
}

/// Returns the words of `text`, and for each the number of its clause.
fn clause_words(text: &str) -> (Vec<String>, Vec<usize>) {
    text.split(CLAUSE_ENDS)
        .zip(0..)
        .flat_map(|(text, clause)| words(text).into_iter().map(move |word| (word, clause)))
        .unzip()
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

#[cfg(test)]
#[path = "person_step_test.rs"]
mod step_tests;
