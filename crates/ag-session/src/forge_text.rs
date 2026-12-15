//! Text the host writes on a forge from commit messages it does not trust:
//! pull request titles and bodies, and the commit messages of graph nodes,
//! in which no mention or issue reference is left intact, no markup can
//! hide text, and no marker makes a forge treat the work as a draft or skip
//! its checks.
//!
//! GitHub notifies whoever an `@name` or `@org/team` mention names, links an
//! `owner/repo#12` reference into that issue's timeline, and closes the issues
//! a pull request targeting the default branch references after a closing
//! keyword, such as `Fixes #12`; GitLab adds more keywords, links `!12`, `&12`,
//! and `GL-12`, mentions `@_name` and `@.name`, resolves `[label:x]` and links
//! `[issue:12]` and `[work_item:12]`, which a closing keyword before them
//! closes, and runs a body line starting with `/` as a quick action. A forge
//! reads them in the rendered text, where neither a code span nor a backslash
//! escape is a guarantee, so the cleaners break the text itself, visibly,
//! without looking for keywords: every `@ alice`, every `# 12` (`\# 12` at a
//! line start, where `# 12` would be a heading), every `! 12` and `& 12`, every
//! `GH- 12` and `GL- 12` (`GL-` after a letter too, which GitLab links), every
//! bracketed reference, `[ label:x]` and `[ issue:12]` among them, every issue,
//! pull request, discussion, merge request, work item, or epic URL without its
//! scheme or `www.`, and a space between every such path segment and its
//! number, since GitHub links `/issues/12` however little stands before it.
//! Each cleaner is idempotent: cleaning its output again changes nothing.
//!
//! Markers are broken the same way. A CI skip marker, `[skip ci]`,
//! `[ci skip]`, `[no ci]`, `[skip actions]`, `[actions skip]` (with a space,
//! `_`, or `-` between the words) or a `skip-checks:` trailer, in any case,
//! would let a pull request or a merge request pass with no check run, so it
//! reads `[ skip ci]` and `skip- checks:`. A title, which a squash merge
//! turns into a commit subject, and the subject of a commit message lose
//! every leading draft marker, `[Draft]`, `(Draft)`, `Draft:`, `[WIP]`,
//! `(WIP)`, and `WIP:`, in any case, and every `fixup!` or `squash!` in
//! either reads `fixup !`, so a forge does not take a commit for one to
//! hold back and mark the request a draft. A body drops the info string of
//! every code fence, since a forge renders a diagram, a map, a table, or a
//! suggestion from it, and escapes a line-leading `/` as `\/`, as does the body
//! of a commit message, which a forge can copy into a description.
//!
//! GitLab renders the squash commit of a title and the merge commit of a commit
//! message as Markdown, so a title and a commit message break the markup that
//! shows an image, an HTML element, a diagram, or math there as well: a space
//! follows every `<` that could start a tag or a comment and every `!` of `![`
//! (a body writes `!\[`), a title turns every run of three or more tildes into
//! apostrophes, as it does backticks, and a commit message drops the info
//! string of every line that looks like a fence, open fence or not, since a
//! forge reads it after text of its own. A space also follows every `]` before
//! a `:` (a body writes `]\:`), so no line, a subject least of all, reads as a
//! link reference definition, `[x]: dest`, which renders nothing and turns a
//! later `[x]` into a link. Other markup, such as a link or `$x$`, stays.
//!
//! Every cleaner runs its steps in one order, and no step after the first
//! two passes deletes a character between two it keeps, so none can join
//! what a pass separated: hidden characters are removed first, the only
//! deletion before the passes; then issue URLs lose their prefixes, a space
//! standing in where neighbours would join, and every issue path segment is
//! set off from its number, which also spaces an ordinary path such as
//! `docs/discussions/2024` as `discussions/ 2024`; then a body's markup is
//! broken and, last, mentions, references, and skip markers, both by inserting
//! characters only. A title and a commit message break their markup the same
//! way, after the references. A title removes its leading markers after that,
//! which leaves a suffix of text already broken. What follows removes only
//! whitespace before a line break, repeated blank lines, the info string of
//! each fence at the end of its line, and the tail past the bound.
//!
//! The fence a body closes when it ends inside one is best effort, since
//! Markdown containers close fences of their own; the host puts its own text
//! before cleaned text, never after it.
//!
//! Not covered, since no rule can tell them from ordinary text: Jira-style
//! keys such as `ABC-12`, commit IDs, and GitLab's `~label`, `%milestone`,
//! and `$snippet` links.
//!
//! Verified against GitHub on 2026-12-04 (`gh` 2.105, Git 2.54), in a private
//! throwaway repository, with the `verify-forge-text` skill: each case of the
//! corpus went out cleaned and raw in a pull request title, a pull request
//! body, the squash commit made of each, and a pushed commit message, and the
//! observations in `tests/contract/forge_text/` fail a test when a cleaner
//! drifts from them. Raw, every case had an effect but the three GitHub
//! ignores (a name behind a hidden character, a draft marker, and a `fixup!`);
//! cleaned, none had one but a link or math, which stay as written:
//! - a broken mention, reference, or keyword renders no mention, makes no
//!   cross-reference, and closes no issue, in a body, the squash commit made of
//!   a title and of a body, and a pushed commit message, also as a character
//!   reference, a path such as `/issues/12`, or a URL without its scheme; a
//!   title itself links nothing on GitHub, so it is read through its squash
//!   commit;
//! - a broken skip marker skips no check, in a pushed commit and in the squash
//!   commit made of a title or a body; GitHub reads a `skip-checks:` trailer
//!   only after two blank lines, which the cleaners collapse, so a cleaned case
//!   alone does not show the break;
//! - no fence's info string renders a diagram or math, and no HTML, image, or
//!   comment is read as such;
//! - a `fixup !` or a draft marker in a title marks no pull request a draft,
//!   which GitHub does not do to a raw one either;
//! - a link reference definition, seen again on 2026-12-05 for the two cases
//!   that hold one: raw, it hid its line in a pull request body (and linked a
//!   later `[x]`), and GitHub showed no commit message or squash commit as
//!   Markdown, so it hid nothing there; cleaned, nothing is hidden and nothing
//!   linked in any channel.
//!
//! Verified against GitLab on 2026-12-04 (GitLab 19.7.0-pre, `glab` 1.133.0,
//! Git 2.54), in a private throwaway project, the same way: each case went out
//! cleaned and raw in a merge request title, a merge request description, and
//! a pushed commit message, merged by squash (title and description) or with a
//! merge commit (commit message), with the templates `%{title}`,
//! `%{description}`, and `%{all_commits}`:
//! - a broken mention, reference, or closing keyword links, notifies, and
//!   closes nothing in the title, the description, and the commit messages a
//!   merge makes, also a `GL-` after a letter, `[issue:12]`, `[work_item:12]`,
//!   and `/issues/incident/12`, which GitLab links, and which `[issue:12]`
//!   after a closing keyword closes;
//! - an escaped line-leading `/` runs no quick action, also when a person edits
//!   the cleaned description in the rich text editor and saves it, which keeps
//!   the escapes; raw, a quick action ran only from the start of a line, none
//!   indented, in a list, a quote, a table, or a fence;
//! - a broken `[skip ci]` or `[ci skip]` leaves a pipeline that ran, where the
//!   raw marker lists one as `skipped`; GitLab ignores `[no ci]`, `[skip
//!   actions]`, `[actions skip]`, and a `skip-checks:` trailer raw;
//! - a `Draft:` marker removed from a title, and a `fixup!` or `squash!`
//!   broken, mark no merge request a draft; raw, GitLab ignores `WIP:` and a
//!   capital `Fixup!`;
//! - no image, HTML element, or diagram or math fence shows in a title, a
//!   description, or the squash or merge commit made of them, though GitLab
//!   renders that commit's message as Markdown; a link and `$x$` math stay as
//!   written;
//! - a link reference definition, seen again on 2026-12-05 for the two cases
//!   that hold one: raw, it hid its line in a description, the squash commit,
//!   and the merge commit, and linked a later `[x]` there; cleaned, the broken
//!   text shows as written in a title, a description, and the commits.
//!
//! Still to verify against a real forge before its first use:
//! - that a team mention is broken: none was sent, since a user's repository
//!   has no team to name;
//! - that anyone is notified or not, which the pages and timelines of a pull
//!   request stand in for;
//! - that the messages of commits the host did not clean are checked before a
//!   branch is published.

/// Characters a title keeps at most.
pub const FORGE_TITLE_MAX_CHARS: usize = 120;

/// Characters a body keeps at most.
pub const FORGE_MARKDOWN_MAX_CHARS: usize = 4_000;

/// Characters of input a cleaner reads per character it may keep, so hostile
/// input costs bounded work.
const INPUT_PER_KEPT_CHAR: usize = 4;

/// Prefixes that make a forge treat a pull request or a merge request as a
/// draft, compared without regard to case.
const DRAFT_MARKERS: [&str; 6] = ["[draft]", "(draft)", "draft:", "[wip]", "(wip)", "wip:"];

/// Words that, before a `!`, make a forge take a commit for one to hold back.
const AUTOSQUASH_WORDS: [&str; 2] = ["fixup", "squash"];

/// The two words between the brackets of each CI skip marker.
const SKIP_MARKER_WORDS: [(&str, &str); 5] = [
    ("skip", "ci"),
    ("ci", "skip"),
    ("no", "ci"),
    ("skip", "actions"),
    ("actions", "skip"),
];

/// Returns `raw` as a one-line forge title of at most
/// [`FORGE_TITLE_MAX_CHARS`] characters: hidden characters removed,
/// whitespace collapsed, backticks turned into apostrophes, since a squash
/// merge copies the title into a commit subject where they mean nothing,
/// mentions, issue references, and CI skip markers broken, and leading draft
/// markers removed, with every `fixup!` or `squash!` broken. A title is
/// plain text, but a squash merge copies it into a commit subject that GitLab
/// renders as Markdown, so every `<` that could start an HTML tag or comment
/// and every `![` is followed by a space, every `]:` is broken as `] :` so no
/// link reference definition hides the subject, and a run of three or more
/// tildes, which could open a fence, becomes apostrophes, as backticks do.
/// Other markup, such as a link, is kept as written. Returns `None` when
/// nothing is left, and the caller supplies host text instead.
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
    // Markers go after the references are broken, which can remove a URL
    // prefix in front of one, and what they leave is a suffix of that text.
    let title = bounded(
        &without_draft_markers(&without_tilde_fences(&without_inline_markup(&neutralized(
            &collapsed, false,
        )))),
        FORGE_TITLE_MAX_CHARS,
    );

    (!title.is_empty()).then_some(title)
}

/// Returns `raw` as a forge Markdown body of at most
/// [`FORGE_MARKDOWN_MAX_CHARS`] characters: hidden characters removed, every
/// `<` that could start an HTML tag or comment broken, character references
/// broken so none spells a character, images and link reference definitions
/// escaped, a line-leading `/` escaped, every fence's info string dropped
/// and an open fence closed as best effort, trailing whitespace and
/// repeated blank lines removed, and mentions, issue references, and CI skip
/// markers broken. Returns `None` when nothing is left, and the caller
/// supplies host text instead.
#[must_use]
pub fn clean_forge_markdown(raw: &str) -> Option<String> {
    let visible = visible_lines(raw);
    // Issue URLs lose their prefixes before markup is broken, so an escape
    // the markup pass writes at a line start cannot be uncovered later.
    let lines = without_repeated_blank_lines(&broken_references(
        &without_markup(&without_quick_actions(&without_issue_url_prefixes(
            &visible,
        ))),
        true,
    ));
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

/// Returns `raw` as a commit message that mentions nobody and references
/// no issue once a forge shows it, for the commits of graph nodes, whose
/// branch is published as a pull request and squash-merged: the subject
/// through the title rules of [`clean_forge_title`], from its first line
/// that is not blank, cut to [`FORGE_TITLE_MAX_CHARS`] with the rest of that
/// line dropped; then a blank line and the body as plain text, tabs turned
/// into spaces, hidden characters removed, mentions, issue references, and
/// CI skip markers broken, every `<` that could start an HTML tag or comment
/// and every `![` followed by a space, every `]:` broken as `] :`, the info
/// string of every code fence dropped, a line-leading `/` escaped, trailing
/// whitespace and repeated blank lines removed. Subject, blank line, and body
/// together are at most [`FORGE_MARKDOWN_MAX_CHARS`] characters, cut mid-line
/// when longer. Git does not render Markdown but GitLab does render the message
/// of a merge commit, so those are the markup that shows an image, an HTML
/// element, a diagram, or math there; nothing else is changed. Returns `None`
/// when nothing is left, which includes a subject of draft markers alone, and
/// the caller supplies host text instead.
///
/// The output is a fixed point: cleaning it again returns it unchanged. A
/// history check compares a stored message against this with the host's
/// own trailer line removed and trailing whitespace trimmed, since the
/// trailer is added after cleaning and outside this bound.
#[must_use]
pub fn clean_forge_commit_message(raw: &str) -> Option<String> {
    let visible = visible_lines(raw);
    let mut lines = visible
        .lines()
        .map(str::trim_end)
        .skip_while(|line| line.trim().is_empty());
    // The first line that is not blank holds a visible character once its
    // leading whitespace is gone, so it cleans to a subject.
    let subject = clean_forge_title(lines.next()?.trim_start())?;
    let body = without_repeated_blank_lines(&without_quick_actions(&without_fence_info(
        &without_inline_markup(&neutralized(&lines.collect::<Vec<_>>().join("\n"), false)),
    )));
    let room = FORGE_MARKDOWN_MAX_CHARS.saturating_sub(subject.chars().count() + 2);
    let body = bounded(&body.join("\n"), room);
    if body.is_empty() {
        return Some(subject);
    }

    Some(format!("{subject}\n\n{body}"))
}

/// The first characters of `raw` a body cleaner reads, with line breaks
/// normalized to `\n`, tabs turned into spaces, and hidden characters
/// removed.
fn visible_lines(raw: &str) -> String {
    input(raw, FORGE_MARKDOWN_MAX_CHARS)
        .collect::<String>()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .map(|character| if character == '\t' { ' ' } else { character })
        .filter(|character| *character == '\n' || !ag_protocol::is_hidden_character(*character))
        .collect()
}

/// The lines of `text` without trailing whitespace, with no blank line at
/// the start and at most one blank line between two others.
fn without_repeated_blank_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut blank = false;
    for line in text.lines() {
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

    lines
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
/// character reference, every image, and every link reference definition.
fn without_markup(text: &str) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut kept = String::with_capacity(text.len() + text.len() / 8);
    for (index, character) in characters.iter().enumerate() {
        let next = characters.get(index + 1).copied();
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
    }

    kept
}

/// `text` with a space after every `<` that could start an HTML tag or
/// comment, after every `!` of an image, `![`, and after every `]` before a
/// `:`, so a forge that renders the text as Markdown shows neither an element
/// nor an image and reads no link reference definition, `[x]: dest`, which
/// would hide its line and turn a later `[x]` into a link. Only spaces are
/// inserted, and a space starts no match, so a second pass finds none.
fn without_inline_markup(text: &str) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut kept = String::with_capacity(text.len() + text.len() / 8);
    for (index, character) in characters.iter().enumerate() {
        let next = characters.get(index + 1).copied();
        kept.push(*character);
        if (*character == '<' && next.is_some_and(starts_tag))
            || (*character == '!' && next == Some('['))
            || (*character == ']' && next == Some(':'))
        {
            kept.push(' ');
        }
    }

    kept
}

/// `text` with every run of three or more tildes turned into apostrophes, as
/// backticks are in a title, so no fence can open on one line, whatever the
/// text before it. A run of fewer tildes is kept.
fn without_tilde_fences(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('~') {
        let (before, tildes) = rest.split_at(start);
        let run = tildes
            .chars()
            .take_while(|character| *character == '~')
            .count();
        kept.push_str(before);
        kept.extend(std::iter::repeat_n(if run >= 3 { '\'' } else { '~' }, run));
        rest = &tildes[run..];
    }
    kept.push_str(rest);

    kept
}

/// `text` with a `\` before each `/` that starts a line or follows only
/// spaces there, which GitLab runs as a quick action.
fn without_quick_actions(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            let indent = line.len() - line.trim_start_matches(' ').len();
            if line[indent..].starts_with('/') {
                format!("{}\\{}", &line[..indent], &line[indent..])
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Drops the info string of every code fence of `text`, inside block quotes
/// and list items too, since a forge renders a diagram, a map, a table, or a
/// suggestion from it, and returns the fence that closes one a top-level
/// fence left open, so cleaned text is less likely to swallow what follows
/// it. A container closes its own fences, so only top-level ones are
/// tracked.
fn with_plain_fences(text: &str) -> (String, Option<String>) {
    let mut open: Option<String> = None;
    let mut kept = Vec::new();
    for line in text.split('\n') {
        let Some((prefix, marker, info)) = fence_parts(line) else {
            kept.push(line.to_string());
            continue;
        };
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
                kept.push(format!("{}{marker}", &line[..prefix]));
                // An indented fence may sit in a list item, which closes it.
                if prefix == 0 {
                    open = Some(marker);
                }
            }
        }
    }

    (kept.join("\n"), open)
}

/// `text` with the info string of every line that looks like a fence dropped,
/// whether or not a fence is open there. A commit message is not read alone:
/// a forge renders it after text of its own, which can leave a fence open, so
/// no line of it may keep an info string a closing fence earlier on could free.
fn without_fence_info(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            fence_parts(line).map_or_else(
                || line.to_string(),
                |(prefix, marker, _)| format!("{}{marker}", &line[..prefix]),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The length of the prefix of containers, the fence marker, and the info
/// string of `line`, when it starts a fence: a backtick fence whose info
/// string holds a backtick is no fence.
fn fence_parts(line: &str) -> Option<(usize, String, &str)> {
    let prefix = container_prefix(line);
    let marker = fence_marker(&line[prefix..])?;
    let info = line[prefix + marker.len()..].trim();

    (!(marker.starts_with('`') && info.contains('`'))).then_some((prefix, marker, info))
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

/// Breaks every mention, every issue reference, `#12`, `!12`, `&12`, `GH-12`,
/// and `GL-12` alike, whatever precedes it, every issue, pull request, merge
/// request, work item, or epic URL, and every CI skip marker, in two passes
/// of one scan each: the first drops the scheme and `www.` of every issue
/// URL, the second breaks mentions, references, and markers in what is left.
/// Nothing the second pass writes starts a URL and nothing the first removes
/// hides a reference from the second, so the result is a fixed point. In
/// `markdown`, a reference that starts a line, after any indentation or
/// container markers, is written `\# 12`, since `# 12` there is a heading.
fn neutralized(text: &str, markdown: bool) -> String {
    broken_references(&without_issue_url_prefixes(text), markdown)
}

/// `text` with every mention, issue reference, and CI skip marker broken,
/// the second pass of [`neutralized`], for text whose issue URLs already lost
/// their prefixes. It only inserts, one space after the `@`, `#`, `!`, `&`,
/// `GH-`, or `GL-` of a reference, after the `[` of a bracketed reference or
/// marker, and after the `skip-` of a trailer, and a `\` before a `#` that
/// would start a heading. A space starts no match, so a second pass finds
/// none.
fn broken_references(text: &str, markdown: bool) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut kept = String::with_capacity(text.len() + text.len() / 4);
    let mut line_start = true;
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        let next = characters.get(index + 1).copied();
        let follows_word = index > 0 && characters[index - 1].is_ascii_alphanumeric();
        if starts_mention(&characters, index) {
            kept.push_str("@ ");
        } else if character == '#' && next.is_some_and(|next| next.is_ascii_digit()) {
            kept.push_str(if markdown && line_start { "\\# " } else { "# " });
        } else if matches!(character, '!' | '&') && next.is_some_and(|next| next.is_ascii_digit()) {
            kept.push(character);
            kept.push(' ');
        } else if folded(character) == 'g'
            && next.is_some_and(|next| match folded(next) {
                'h' => !follows_word,
                'l' => true,
                _ => false,
            })
            && characters.get(index + 2) == Some(&'-')
            && characters.get(index + 3).is_some_and(char::is_ascii_digit)
        {
            kept.extend(&characters[index..index + 3]);
            kept.push(' ');
            index += 3;
            line_start = false;
            continue;
        } else if character == '[' && opens_bracketed_reference(&characters, index) {
            kept.push_str("[ ");
        } else if is_skip_checks_trailer(&characters, index) {
            kept.extend(&characters[index..index + SKIP_CHECKS_HEAD]);
            kept.push(' ');
            index += SKIP_CHECKS_HEAD;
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

/// `character` for a comparison without regard to case: lowercase ASCII, and
/// the two letters Unicode case folding makes of an ASCII `s` and `k`.
fn folded(character: char) -> char {
    match character {
        '\u{17f}' => 's',
        '\u{212a}' => 'k',
        other => other.to_ascii_lowercase(),
    }
}

/// Where `expected`, which is lowercase, ends in `characters` when it starts
/// at `at`, without regard to case.
fn word_at(characters: &[char], at: usize, expected: &str) -> Option<usize> {
    let end = at + expected.chars().count();
    let window = characters.get(at..end)?;

    window
        .iter()
        .map(|character| folded(*character))
        .eq(expected.chars())
        .then_some(end)
}

/// Whether the `@` at `at` starts a mention: a name follows it that starts
/// with a letter, a digit, an underscore, or dots and then one of those or a
/// hyphen.
fn starts_mention(characters: &[char], at: usize) -> bool {
    if characters[at] != '@' {
        return false;
    }
    let after = &characters[at + 1..];
    let dots = after
        .iter()
        .take_while(|character| **character == '.')
        .count();

    after.get(dots).is_some_and(|name| {
        name.is_ascii_alphanumeric() || *name == '_' || (dots > 0 && *name == '-')
    })
}

/// Whether the `[` at `at` opens a bracketed GitLab reference or a CI skip
/// marker: the kind of a reference and a colon follow it, or two words of a
/// skip marker with spaces, underscores, or hyphens between them and a `]`
/// after them.
fn opens_bracketed_reference(characters: &[char], at: usize) -> bool {
    BRACKETED_REFERENCES
        .iter()
        .any(|kind| word_at(characters, at + 1, kind).is_some())
        || SKIP_MARKER_WORDS.iter().any(|(first, second)| {
            let Some(after_first) = word_at(characters, at + 1, first) else {
                return false;
            };
            let after_gap = after_first
                + characters[after_first..]
                    .iter()
                    .take_while(|character| {
                        character.is_whitespace() || matches!(**character, '_' | '-')
                    })
                    .count();

            after_gap > after_first
                && word_at(characters, after_gap, second)
                    .is_some_and(|end| characters.get(end) == Some(&']'))
        })
}

/// The kinds of a bracketed GitLab reference, each with the colon that
/// follows it: `[issue:12]` links an issue and, after a closing keyword,
/// closes it, and `[label:x]` sets nothing but is broken with the rest.
const BRACKETED_REFERENCES: [&str; 9] = [
    "label:",
    "issue:",
    "work_item:",
    "epic:",
    "cadence:",
    "vulnerability:",
    "feature_flag:",
    "contact:",
    "wiki_page:",
];

/// The length of `skip-`, after which a `skip-checks:` trailer is broken.
const SKIP_CHECKS_HEAD: usize = 5;

/// Whether `skip-checks`, which a forge reads before a colon as a trailer
/// that skips checks, starts at `at`, with whitespace on its line allowed
/// before the colon.
fn is_skip_checks_trailer(characters: &[char], at: usize) -> bool {
    word_at(characters, at, "skip-checks").is_some_and(|end| {
        characters[end..]
            .iter()
            .find(|character| !character.is_whitespace() || **character == '\n')
            == Some(&':')
    })
}

/// `text` without its leading draft markers, which a forge reads as a request
/// to hold the work back, and with the `!` of every `fixup!` and `squash!`
/// set off by a space, which a forge reads anywhere in a title as a commit to
/// hold back. Each marker is followed by whitespace that goes with it, so the
/// rest starts at visible text.
fn without_draft_markers(text: &str) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut start = 0;
    while let Some(end) = DRAFT_MARKERS
        .iter()
        .find_map(|marker| word_at(&characters, start, marker))
    {
        start = end
            + characters[end..]
                .iter()
                .take_while(|character| character.is_whitespace())
                .count();
    }
    let rest = &characters[start..];
    let mut kept = String::with_capacity(text.len() + 1);
    let mut index = 0;
    while index < rest.len() {
        let marker_end = AUTOSQUASH_WORDS
            .iter()
            .find_map(|word| word_at(rest, index, word))
            .filter(|end| rest.get(*end) == Some(&'!'));
        if let Some(end) = marker_end {
            kept.extend(&rest[index..end]);
            kept.push(' ');
            index = end;
        } else {
            kept.push(rest[index]);
            index += 1;
        }
    }

    kept
}

/// Path segments that make a path an issue's, a pull request's, a merge
/// request's, a work item's, an epic's, or a discussion's when a digit
/// follows them: GitHub links them as an issue reference wherever they stand,
/// with no host before them, and GitLab links them in a URL.
const ISSUE_URL_SEGMENTS: [&str; 8] = [
    "/issues/",
    "/issues/incident/",
    "/pull/",
    "/pulls/",
    "/discussions/",
    "/merge_requests/",
    "/work_items/",
    "/epics/",
];

/// Characters that end a URL.
const URL_DELIMITERS: &str = "<>()[]|`\"'";

/// `text` without the scheme and `www.` of each issue or pull request
/// URL that does not directly follow a letter, so it links nothing, in one
/// scan: each URL token is measured once, with the last issue segment in
/// it, and every prefix in the token is decided against that.
///
/// A removed prefix never joins its neighbours: when the character kept
/// before it is no delimiter, a space takes its place. So every token of the
/// output is a run of characters that stood together in the input, after
/// the same kind of character, and reaches no further than it did there;
/// a scheme or `www.` that does not follow a letter and is followed in its
/// token by an issue segment would therefore have been one in the input,
/// where the scan, which looks at every kept character, removed it. The
/// output thus holds none, and cleaning it again changes nothing. Each step
/// keeps or removes at least one character, so the scan ends after at most
/// as many steps as `text` has characters.
///
/// A second scan, [`with_spaced_issue_numbers`], then sets every issue
/// segment off from its number, which no prefix removal can undo; the claims
/// above about tokens hold for the first scan alone.
fn without_issue_url_prefixes(text: &str) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let is_delimiter =
        |character: char| character.is_whitespace() || URL_DELIMITERS.contains(character);
    let mut kept = String::with_capacity(text.len());
    let mut token_end = 0;
    let mut last_segment = None;
    let mut index = 0;
    while index < characters.len() {
        if index >= token_end && !is_delimiter(characters[index]) {
            token_end = index
                + characters[index..]
                    .iter()
                    .take_while(|character| !is_delimiter(**character))
                    .count();
            last_segment = last_issue_segment(&characters[index..token_end]).map(|at| index + at);
        }
        let follows_letter = index > 0 && characters[index - 1].is_ascii_alphabetic();
        let prefix = if follows_letter || index >= token_end {
            0
        } else {
            url_prefix_length(&characters[index..token_end])
        };
        if prefix > 0 && last_segment.is_some_and(|segment| segment >= index + prefix) {
            if kept
                .chars()
                .next_back()
                .is_some_and(|last| !is_delimiter(last))
            {
                kept.push(' ');
            }
            index += prefix;
            continue;
        }
        kept.push(characters[index]);
        index += 1;
    }

    with_spaced_issue_numbers(&kept)
}

/// `text` with a space between every issue segment and the digit after it,
/// wherever it stands, since GitHub links `/issues/12` and `/pull/12` to
/// that issue with no host and no scheme before them. A space is the only
/// change, so no segment is left in front of a digit, and cleaning the output
/// again changes nothing.
fn with_spaced_issue_numbers(text: &str) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut spaced = String::with_capacity(text.len() + 8);
    let mut index = 0;
    while index < characters.len() {
        if let Some(length) = issue_segment_at(&characters, index) {
            spaced.extend(&characters[index..index + length]);
            spaced.push(' ');
            index += length;
        } else {
            spaced.push(characters[index]);
            index += 1;
        }
    }

    spaced
}

/// The length of the scheme and `www.` that start `token`, 0 for none.
fn url_prefix_length(token: &[char]) -> usize {
    let starts_with = |at: usize, expected: &str| {
        token.get(at..at + expected.len()).is_some_and(|start| {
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

    scheme + if starts_with(scheme, "www.") { 4 } else { 0 }
}

/// Where in `token` the last issue segment followed by a digit starts.
fn last_issue_segment(token: &[char]) -> Option<usize> {
    (0..token.len())
        .rev()
        .find(|&start| issue_segment_at(token, start).is_some())
}

/// The length of the issue segment that starts at `start` in `characters`
/// and is followed by a digit, whatever its case.
fn issue_segment_at(characters: &[char], start: usize) -> Option<usize> {
    ISSUE_URL_SEGMENTS.iter().find_map(|segment| {
        let length = segment.chars().count();
        let window = characters.get(start..start + length)?;

        (window
            .iter()
            .map(char::to_ascii_lowercase)
            .eq(segment.chars())
            && characters
                .get(start + length)
                .is_some_and(char::is_ascii_digit))
        .then_some(length)
    })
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
