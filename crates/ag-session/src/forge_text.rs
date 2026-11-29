//! Text the host writes on a forge from commit messages it does not trust:
//! pull request titles and bodies in which no mention or issue reference is
//! left intact, and no markup can hide text.
//!
//! GitHub notifies whoever an `@name` or `@org/team` mention names, links an
//! `owner/repo#12` reference into that issue's timeline, and closes the
//! issues a pull request targeting the default branch references after a
//! closing keyword, such as `Fixes #12`; GitLab adds more keywords and runs a
//! body line starting with `/` as a quick action. A forge reads them in the
//! rendered text, where neither a code span nor a backslash escape is a
//! guarantee, so the cleaners break the text itself, visibly, without
//! looking for keywords: every `@ alice`, every `# 12` (`\# 12` at a line
//! start, where `# 12` would be a heading), every `GH- 12`, and every issue
//! or pull request URL without its scheme or `www.`. Each cleaner is
//! idempotent: cleaning its output again changes nothing.
//!
//! The fence a body closes when it ends inside one is best effort, since
//! Markdown containers close fences of their own; the host puts its own text
//! before cleaned text, never after it.
//!
//! Must be verified against a real forge before first use:
//! - that a broken mention, reference, or keyword notifies nobody and closes no
//!   issue, in a body, in a title, and in the squash commit made of them;
//! - that a URL without its scheme or `www.` links and closes nothing;
//! - that an escaped line-leading `/` runs no GitLab quick action;
//! - that the commit message pushed with the branch, which the cleaners never
//!   see, notifies nobody.

/// Characters a title keeps at most.
pub const FORGE_TITLE_MAX_CHARS: usize = 120;

/// Characters a body keeps at most.
pub const FORGE_MARKDOWN_MAX_CHARS: usize = 4_000;

/// Characters of input a cleaner reads per character it may keep, so hostile
/// input costs bounded work.
const INPUT_PER_KEPT_CHAR: usize = 4;

/// Fence info strings GitHub renders as diagrams or maps instead of code.
const RENDERED_FENCES: [&str; 5] = ["mermaid", "geojson", "topojson", "stl", "math"];

/// Returns `raw` as a one-line forge title of at most
/// [`FORGE_TITLE_MAX_CHARS`] characters: hidden characters removed,
/// whitespace collapsed, backticks turned into apostrophes, since a squash
/// merge copies the title into a commit subject where they mean nothing,
/// and mentions and issue references broken. A title is plain text, so its
/// markup is kept as written. Returns `None` when nothing is left, and the
/// caller supplies host text instead.
#[must_use]
pub fn clean_forge_title(raw: &str) -> Option<String> {
    let flat = input(raw, FORGE_TITLE_MAX_CHARS)
        .map(|character| {
            if character.is_whitespace() {
                ' '
            } else if character == '`' {
                '\''
            } else {
                character
            }
        })
        .filter(|character| !ag_protocol::is_hidden_character(*character))
        .collect::<String>();
    let collapsed = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = bounded(&neutralized(&collapsed, false), FORGE_TITLE_MAX_CHARS);

    (!title.is_empty()).then_some(title)
}

/// Returns `raw` as a forge Markdown body of at most
/// [`FORGE_MARKDOWN_MAX_CHARS`] characters: hidden characters removed, every
/// `<` that could start an HTML tag or comment broken, character references
/// broken so none spells a character, images and link reference definitions
/// escaped, a line-leading `/` escaped, diagram fences turned into plain
/// code and an open fence closed as best effort, trailing whitespace and
/// repeated blank lines removed, and mentions and issue references broken.
/// Returns `None` when nothing is left, and the caller supplies host text
/// instead.
#[must_use]
pub fn clean_forge_markdown(raw: &str) -> Option<String> {
    let visible = input(raw, FORGE_MARKDOWN_MAX_CHARS)
        .collect::<String>()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .map(|character| if character == '\t' { ' ' } else { character })
        .filter(|character| *character == '\n' || !ag_protocol::is_hidden_character(*character))
        .collect::<String>();
    let neutral = neutralized(&without_markup(&visible), true);
    let mut lines = Vec::new();
    let mut blank = false;
    for line in neutral.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank = !lines.is_empty();
            continue;
        }
        if blank {
            lines.push(String::new());
            blank = false;
        }
        lines.push(line.to_string());
    }
    let mut room = FORGE_MARKDOWN_MAX_CHARS;
    let body = loop {
        let cut = bounded(&lines.join("\n"), room);
        let (fenced, closing) = with_plain_fences(&cut);
        let Some(closing) = closing else {
            break fenced;
        };
        let needed = fenced.chars().count() + 1 + closing.chars().count();
        if needed <= FORGE_MARKDOWN_MAX_CHARS {
            break format!("{fenced}\n{closing}");
        }
        room = FORGE_MARKDOWN_MAX_CHARS.saturating_sub(closing.chars().count() + 1);
    };

    (!body.is_empty()).then_some(body)
}

/// The first characters of `raw` that a cleaner bounded to `max_chars`
/// reads.
fn input(raw: &str, max_chars: usize) -> impl Iterator<Item = char> + '_ {
    raw.chars().take(max_chars * INPUT_PER_KEPT_CHAR)
}

/// Whether `character` after a `<` makes it start a tag or a comment.
fn starts_tag(character: char) -> bool {
    character.is_ascii_alphabetic() || "/!?".contains(character)
}

/// Breaks, in one pass, every `<` that could start an HTML tag or comment,
/// which keeps the text that looks like one, such as `Vec<String>`, every
/// character reference, every image, every link reference definition, and
/// every line-leading `/`, which GitLab runs as a quick action.
fn without_markup(text: &str) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut kept = String::with_capacity(text.len() + text.len() / 8);
    let mut line_start = true;
    for (index, character) in characters.iter().enumerate() {
        let next = characters.get(index + 1).copied();
        if *character == '/' && line_start {
            kept.push('\\');
        }
        kept.push(*character);
        match character {
            '<' if next.is_some_and(starts_tag) => kept.push(' '),
            '&' if next.is_some_and(|next| next.is_ascii_alphanumeric() || next == '#') => {
                kept.push(' ');
            }
            '!' if next == Some('[') => kept.push('\\'),
            ']' if next == Some(':') => kept.push('\\'),
            _ => {}
        }
        line_start = *character == '\n' || (line_start && *character == ' ');
    }

    kept
}

/// Turns every diagram fence of `text` into a plain code fence, inside
/// block quotes and list items too, and returns the fence that closes one a
/// top-level fence left open, so cleaned text is less likely to swallow what
/// follows it. A container closes its own fences, so only top-level ones
/// are tracked.
fn with_plain_fences(text: &str) -> (String, Option<String>) {
    let mut open: Option<String> = None;
    let mut kept = Vec::new();
    for line in text.split('\n') {
        let prefix = container_prefix(line);
        let Some(marker) = fence_marker(&line[prefix..]) else {
            kept.push(line.to_string());
            continue;
        };
        let info = line[prefix + marker.len()..].trim();
        if marker.starts_with('`') && info.contains('`') {
            kept.push(line.to_string());
            continue;
        }
        let top_level = prefix <= 3 && line[..prefix].bytes().all(|byte| byte == b' ');
        match &open {
            Some(opening) if top_level => {
                if marker.starts_with(opening.as_str()) && info.is_empty() {
                    open = None;
                }
                kept.push(line.to_string());
            }
            Some(_) => kept.push(line.to_string()),
            None => {
                let word = info.split_whitespace().next().unwrap_or_default();
                let is_rendered = RENDERED_FENCES
                    .iter()
                    .any(|rendered| word.eq_ignore_ascii_case(rendered));
                kept.push(if is_rendered {
                    format!("{}{marker}", &line[..prefix])
                } else {
                    line.to_string()
                });
                // An indented fence may sit in a list item, which closes it.
                if prefix == 0 {
                    open = Some(marker);
                }
            }
        }
    }

    (kept.join("\n"), open)
}

/// The length of the run of indentation, block quote markers, and list
/// markers that starts `line`, after which a fence may start.
fn container_prefix(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut index = 0;
    loop {
        while bytes.get(index) == Some(&b' ') {
            index += 1;
        }
        match bytes.get(index) {
            Some(b'>') => index += 1,
            Some(b'-' | b'*' | b'+') if bytes.get(index + 1) == Some(&b' ') => index += 2,
            Some(digit) if digit.is_ascii_digit() => {
                let digits = bytes[index..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                let after = index + digits;
                if matches!(bytes.get(after), Some(b'.' | b')'))
                    && bytes.get(after + 1) == Some(&b' ')
                {
                    index = after + 2;
                } else {
                    return index;
                }
            }
            _ => return index,
        }
    }
}

/// The run of three or more backticks or tildes that starts `line`, if any.
fn fence_marker(line: &str) -> Option<String> {
    let first = line
        .chars()
        .next()
        .filter(|first| matches!(first, '`' | '~'))?;
    let marker = line
        .chars()
        .take_while(|character| *character == first)
        .collect::<String>();

    (marker.len() >= 3).then_some(marker)
}

/// Breaks, in one pass, every mention, every issue reference, `#12` and
/// `GH-12` alike, whatever precedes it, and every issue or pull request URL.
/// In `markdown`, a reference that starts a line, after any indentation or
/// container markers, is written `\# 12`, since `# 12` there is a heading.
fn neutralized(text: &str, markdown: bool) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut kept = String::with_capacity(text.len() + text.len() / 4);
    let mut line_start = true;
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        let next = characters.get(index + 1).copied();
        let follows_word = index > 0 && characters[index - 1].is_ascii_alphanumeric();
        if !follows_word && let Some(skip) = issue_url_prefix(&characters[index..]) {
            index += skip;
            line_start = false;
            continue;
        }
        if character == '@' && next.is_some_and(|next| next.is_ascii_alphanumeric()) {
            kept.push_str("@ ");
        } else if character == '#' && next.is_some_and(|next| next.is_ascii_digit()) {
            kept.push_str(if markdown && line_start { "\\# " } else { "# " });
        } else if !follows_word
            && character.eq_ignore_ascii_case(&'g')
            && next.is_some_and(|next| next.eq_ignore_ascii_case(&'h'))
            && characters.get(index + 2) == Some(&'-')
            && characters.get(index + 3).is_some_and(char::is_ascii_digit)
        {
            kept.extend(&characters[index..index + 3]);
            kept.push(' ');
            index += 3;
            line_start = false;
            continue;
        } else {
            kept.push(character);
        }
        line_start = character == '\n' || (line_start && " >-*+.)0123456789".contains(character));
        index += 1;
    }

    kept
}

/// How many characters of the scheme and `www.` to drop from the issue or
/// pull request URL starting `characters`, if one does, so it links nothing.
fn issue_url_prefix(characters: &[char]) -> Option<usize> {
    let starts_with = |at: usize, expected: &str| {
        characters
            .get(at..at + expected.len())
            .is_some_and(|start| {
                start
                    .iter()
                    .zip(expected.chars())
                    .all(|(character, expected)| character.eq_ignore_ascii_case(&expected))
            })
    };
    let scheme = ["https://", "http://"]
        .into_iter()
        .find(|scheme| starts_with(0, scheme))
        .map_or(0, str::len);
    let prefix = scheme + if starts_with(scheme, "www.") { 4 } else { 0 };
    if prefix == 0 {
        return None;
    }
    let url = characters[prefix..]
        .iter()
        .take_while(|character| !character.is_whitespace() && !"<>()[]|`\"'".contains(**character))
        .collect::<String>()
        .to_ascii_lowercase();
    let is_issue = ["/issues/", "/pull/", "/pulls/", "/merge_requests/"]
        .iter()
        .any(|segment| {
            url.split(segment).skip(1).any(|rest| {
                rest.chars()
                    .next()
                    .is_some_and(|first| first.is_ascii_digit())
            })
        });

    is_issue.then_some(prefix)
}

/// `text` cut to at most `max_chars` characters, without trailing
/// whitespace.
fn bounded(text: &str, max_chars: usize) -> String {
    text.chars()
        .take(max_chars)
        .collect::<String>()
        .trim_end()
        .to_string()
}

#[cfg(test)]
#[path = "forge_text_test.rs"]
mod tests;
