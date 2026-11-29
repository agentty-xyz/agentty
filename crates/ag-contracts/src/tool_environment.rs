//! Host-chosen variables added to the environment of an agent's tool
//! commands, such as the build job caps of a graph writer.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;

/// Names the cap itself, so wrappers of toolchains without a variable of
/// their own can read it.
pub const BUILD_JOBS_VARIABLE: &str = "AGENTTY_BUILD_JOBS";

/// The user's variables that [`ToolEnvironment::with_build_jobs`] reads,
/// and the only ones it can set.
pub const BUILD_JOB_VARIABLES: [&str; 5] = [
    BUILD_JOBS_VARIABLE,
    "CARGO_BUILD_JOBS",
    MAKE_FLAGS_VARIABLE,
    "NEXTEST_TEST_THREADS",
    "RUST_TEST_THREADS",
];

/// `make` options, whose job limit [`ToolEnvironment`] may lower.
const MAKE_FLAGS_VARIABLE: &str = "MAKEFLAGS";

/// `make` options that take the rest of their word, or else the next word,
/// as their argument.
const MAKE_ARGUMENT_FLAGS: [char; 6] = ['C', 'E', 'I', 'W', 'f', 'o'];

/// Long `make` options that take the next word as their argument when they
/// are not written with `=`.
const MAKE_ARGUMENT_OPTIONS: [&str; 10] = [
    "--assume-new",
    "--assume-old",
    "--directory",
    "--eval",
    "--file",
    "--include-dir",
    "--makefile",
    "--new-file",
    "--old-file",
    "--what-if",
];

/// Long `make` options whose optional argument the manual documents only
/// after `=`.
const MAKE_OPTIONAL_ARGUMENT_OPTIONS: [&str; 3] = ["jobs", "load-average", "max-load"];

/// Variables the host adds to the environment of the tool commands an agent
/// runs during one turn, replacing inherited values of the same names.
///
/// Only the host builds them, never model output. External agents receive
/// them in the environment of their process, which their tool commands
/// inherit; in-process harness turns grant them to `bash`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolEnvironment(BTreeMap<String, String>);

impl ToolEnvironment {
    /// Caps parallel build and test work at `jobs`, without ever raising it.
    ///
    /// `inherited` returns the value a variable of [`BUILD_JOB_VARIABLES`]
    /// has in the user's own environment. An unset count variable is set to
    /// `jobs`, and a positive count above `jobs` is lowered to it; any other
    /// value, such as a lower count, a negative one, or a word, is left
    /// alone. `MAKEFLAGS` is changed only when its last job limit asks for
    /// more than `jobs`, or for unlimited jobs: `-j<jobs>` then goes after
    /// the options, before a `--` word. A `make` that runs one job by default
    /// keeps doing so, and a `MAKEFLAGS` that names a live jobserver, that
    /// escapes characters with a backslash, which word splitting here would
    /// misread, that follows `--jobs`, `--load-average` or `--max-load` with
    /// a separate number, which the manual leaves undefined, or that was not
    /// valid Unicode, is left alone. Variables left
    /// alone are not added.
    pub fn with_build_jobs(jobs: NonZeroUsize, inherited: impl Fn(&str) -> Option<String>) -> Self {
        let mut variables = BTreeMap::new();
        for name in BUILD_JOB_VARIABLES {
            let inherited = inherited(name);
            let value = if name == MAKE_FLAGS_VARIABLE {
                inherited.and_then(|flags| capped_make_flags(&flags, jobs))
            } else {
                capped_count(inherited.as_deref(), jobs)
            };
            if let Some(value) = value {
                variables.insert(name.to_string(), value);
            }
        }

        Self(variables)
    }

    /// Whether the host adds no variable.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the value added for `name`, if any.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    /// Lists the added variables by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

/// Returns the count to set: `jobs` when `inherited` is unset or a positive
/// count above it, and nothing when it is any other value.
fn capped_count(inherited: Option<&str>, jobs: NonZeroUsize) -> Option<String> {
    let Some(inherited) = inherited else {
        return Some(jobs.to_string());
    };

    inherited
        .trim()
        .parse::<usize>()
        .is_ok_and(|count| count > jobs.get())
        .then(|| jobs.to_string())
}

/// Returns `flags` with `-j<jobs>` added when they ask for more jobs than
/// `jobs`, and nothing otherwise.
fn capped_make_flags(flags: &str, jobs: NonZeroUsize) -> Option<String> {
    if flags.contains(char::REPLACEMENT_CHARACTER) || flags.contains('\\') {
        return None;
    }
    let parsed = MakeFlags::parse(flags);
    let too_many = match parsed.jobs {
        MakeJobs::Serial => false,
        MakeJobs::Unlimited => true,
        MakeJobs::Limit(limit) => limit > jobs.get(),
    };
    if parsed.has_jobserver || parsed.uncertain || !too_many {
        return None;
    }

    Some(match parsed.separator {
        Some(index) => format!("{}-j{jobs} {}", &flags[..index], &flags[index..]),
        None => format!("{} -j{jobs}", flags.trim_end()),
    })
}

/// What one `MAKEFLAGS` value asks of `make`.
#[derive(Debug, Default)]
struct MakeFlags {
    /// Whether it names a jobserver a parent `make` runs, which sub-makes
    /// join regardless of any job limit.
    has_jobserver: bool,
    /// The last job request, which `make` obeys.
    jobs: MakeJobs,
    /// Byte index of the `--` word that ends the options, if any.
    separator: Option<usize>,
    /// Whether some word could be read two ways, so the value is left alone.
    uncertain: bool,
}

/// One job request of `make`.
#[derive(Debug, Default, Eq, PartialEq)]
enum MakeJobs {
    /// No request: one job at a time.
    #[default]
    Serial,
    /// `-j` without a positive count.
    Unlimited,
    /// `-j<n>`.
    Limit(usize),
}

impl MakeFlags {
    /// Reads `flags` as `make` does: single-letter options, also combined
    /// and in a first word without a dash, long options, and nothing after a
    /// `--` word. Words holding `=` are variable definitions.
    fn parse(flags: &str) -> Self {
        let words = words(flags);
        let mut parsed = Self::default();
        let mut index = 0;
        while let Some(&(start, word)) = words.get(index) {
            let next = words.get(index + 1).map(|(_, word)| *word);
            let is_first = index == 0;
            index += 1;
            if word == "--" {
                parsed.separator = Some(start);
                break;
            }
            let consumed_next = if let Some(option) = word.strip_prefix("--") {
                parsed.read_long_option(option, next)
            } else if let Some(letters) = word.strip_prefix('-') {
                parsed.read_letters(letters, next)
            } else {
                // `make` reads a dashless first word without `=` as letters.
                is_first && !word.contains('=') && parsed.read_letters(word, next)
            };
            if consumed_next {
                index += 1;
            }
        }

        parsed
    }

    /// Reads one long option, returning whether it took `next` as its
    /// argument.
    ///
    /// The manual gives `--jobs`, `--load-average` and `--max-load` an
    /// optional argument only after `=`. When one of them is followed by a
    /// separate number, whether `make` takes that word as the argument is not
    /// documented, so the whole value is marked uncertain.
    fn read_long_option(&mut self, option: &str, next: Option<&str>) -> bool {
        if option.starts_with("jobserver-auth") || option.starts_with("jobserver-fds") {
            self.has_jobserver = true;

            return false;
        }
        if MAKE_OPTIONAL_ARGUMENT_OPTIONS.contains(&option) && next.is_some_and(is_number) {
            self.uncertain = true;

            return false;
        }
        if option == "jobs" {
            self.jobs = MakeJobs::Unlimited;

            return false;
        }
        if let Some(count) = option.strip_prefix("jobs=") {
            self.jobs = MakeJobs::from_count(count);

            return false;
        }

        MAKE_ARGUMENT_OPTIONS.contains(&format!("--{option}").as_str())
    }

    /// Reads a word of single-letter options, returning whether its last
    /// option took `next` as its argument.
    fn read_letters(&mut self, letters: &str, next: Option<&str>) -> bool {
        for (position, letter) in letters.char_indices() {
            let rest = &letters[position + letter.len_utf8()..];
            if letter == 'j' {
                return self.read_job_count(rest, next);
            }
            if MAKE_ARGUMENT_FLAGS.contains(&letter) {
                return rest.is_empty();
            }
            if letter == 'l' {
                // A load limit attached, or else the next word if it is a
                // number.
                return rest.is_empty() && next.is_some_and(is_number);
            }
        }

        false
    }

    /// Reads the argument of `-j`: `attached` when present, else `next` when
    /// it is a count. Returns whether it took `next`.
    fn read_job_count(&mut self, attached: &str, next: Option<&str>) -> bool {
        if !attached.is_empty() {
            self.jobs = MakeJobs::from_count(attached);

            return false;
        }
        if let Some(count) =
            next.filter(|word| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit()))
        {
            self.jobs = MakeJobs::from_count(count);

            return true;
        }
        self.jobs = MakeJobs::Unlimited;

        false
    }
}

/// Whether `word` is a number `make` would read as an option argument:
/// digits with at most one decimal point.
fn is_number(word: &str) -> bool {
    word.bytes().any(|byte| byte.is_ascii_digit())
        && word
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && word.bytes().filter(|byte| *byte == b'.').count() <= 1
}

impl MakeJobs {
    /// Reads a `-j` argument: a positive count, or else unlimited.
    fn from_count(count: &str) -> Self {
        count
            .parse::<usize>()
            .ok()
            .filter(|count| *count > 0)
            .map_or(Self::Unlimited, Self::Limit)
    }
}

/// Splits `flags` into whitespace-separated words with their byte index.
fn words(flags: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut start = None;
    for (index, character) in flags.char_indices() {
        match (character.is_whitespace(), start) {
            (true, Some(word_start)) => {
                words.push((word_start, &flags[word_start..index]));
                start = None;
            }
            (false, None) => start = Some(index),
            _ => {}
        }
    }
    if let Some(word_start) = start {
        words.push((word_start, &flags[word_start..]));
    }

    words
}

#[cfg(test)]
#[path = "tool_environment_test.rs"]
mod tests;
