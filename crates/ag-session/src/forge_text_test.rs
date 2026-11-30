//! Hostile commit text through the forge cleaners: every mention and issue
//! reference is broken in the text itself, no markup survives to hide text
//! or reach the host's text, cleaning twice changes nothing, and hostile
//! input costs bounded work.

use std::time::{Duration, Instant};

use super::{
    FORGE_MARKDOWN_MAX_CHARS, FORGE_TITLE_MAX_CHARS, clean_forge_commit_message,
    clean_forge_markdown, clean_forge_title,
};

/// The cleaned body of `raw`, empty when nothing is left.
fn body(raw: &str) -> String {
    clean_forge_markdown(raw).unwrap_or_default()
}

/// The cleaned title of `raw`, empty when nothing is left.
fn title(raw: &str) -> String {
    clean_forge_title(raw).unwrap_or_default()
}

#[test]
fn titles_are_one_bounded_line_without_hidden_text_or_backticks() {
    // Arrange
    let cases = [
        ("Add  the\tparser\nand tests", "Add the parser and tests"),
        ("  padded  ", "padded"),
        ("ab\u{200b}c\u{202e}d\u{e0041}", "abcd"),
        ("Use `cargo` here", "Use 'cargo' here"),
        ("<b>bold</b> & <i>kept</i>", "<b>bold</b> & <i>kept</i>"),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(title(raw), expected, "{raw:?}");
    }
}

#[test]
fn a_title_or_body_with_nothing_left_says_so() {
    // Arrange, Act, Assert
    for raw in ["", "   ", "\u{0}\u{7}\u{200b}"] {
        assert_eq!(clean_forge_title(raw), None, "{raw:?}");
        assert_eq!(clean_forge_markdown(raw), None, "{raw:?}");
    }
}

#[test]
fn titles_break_mentions_and_references_without_backticks() {
    // Arrange: a squash merge copies the title into a commit subject.
    let cases = [
        ("Ping @alice", "Ping @ alice"),
        ("Fixes #12 in parser", "Fixes # 12 in parser"),
        ("`Fixes #12`", "'Fixes # 12'"),
        ("See octo-org/octo-repo#100", "See octo-org/octo-repo# 100"),
        ("mail a@b.com", "mail a@ b.com"),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(title(raw), expected, "{raw:?}");
    }
}

#[test]
fn titles_stop_at_their_bound() {
    // Arrange
    let long = "x".repeat(FORGE_TITLE_MAX_CHARS + 30);
    let edge = format!("{} @someone", "y".repeat(FORGE_TITLE_MAX_CHARS - 5));

    // Act
    let bounded = title(&long);
    let at_edge = title(&edge);

    // Assert
    assert_eq!(bounded.chars().count(), FORGE_TITLE_MAX_CHARS);
    assert!(at_edge.chars().count() <= FORGE_TITLE_MAX_CHARS);
    assert!(!at_edge.contains("@s"), "{at_edge}");
}

#[test]
fn bodies_break_every_mention_whatever_surrounds_it() {
    // Arrange: escapes, adjacency, code spans and fences, links, emphasis,
    // tables, team mentions, URLs, and repeated signs.
    let cases = [
        ("thanks @alice", "thanks @ alice"),
        ("\\@alice", "\\@ alice"),
        ("@a@alice", "@ a@ alice"),
        ("Fixes #1@alice", "Fixes # 1@ alice"),
        (
            "team @octo-org/core-team ok",
            "team @ octo-org/core-team ok",
        ),
        ("in code `@carol`", "in code `@ carol`"),
        ("```\n@dave\n```", "```\n@ dave\n```"),
        (
            "see [@erin](https://example.com)",
            "see [@ erin](https://example.com)",
        ),
        ("**@frank**", "**@ frank**"),
        ("|@grace|x|", "|@ grace|x|"),
        ("https://example.com/@heidi", "https://example.com/@ heidi"),
        ("@@ivan", "@@ ivan"),
        ("@-notaname @", "@-notaname @"),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(body(raw), expected, "{raw:?}");
    }
}

#[test]
fn bodies_break_every_reference_whatever_precedes_it() {
    // Arrange: keywords listed or not, any spacing, line breaks, links,
    // escapes, tables, other repositories, and `GH-` references.
    let cases = [
        ("Fixes #2", "Fixes # 2"),
        ("Fixes: #5", "Fixes: # 5"),
        ("fixes#11", "fixes# 11"),
        ("Fixes         #12", "Fixes         # 12"),
        ("Fixes         \n#12", "Fixes\n\\# 12"),
        (
            "[Fixes](https://example.com) #12",
            "[Fixes](https://example.com) # 12",
        ),
        ("octo/repo\\#12", "octo/repo\\# 12"),
        (
            "Implements #12, Closing #13",
            "Implements # 12, Closing # 13",
        ),
        ("see #3", "see # 3"),
        ("|fixes|#14|", "|fixes|# 14|"),
        (
            "Resolves octo-org/octo-repo#8",
            "Resolves octo-org/octo-repo# 8",
        ),
        ("resolved GH-9 gh-10", "resolved GH- 9 gh- 10"),
        ("sigh-1 GH-x", "sigh-1 GH-x"),
        ("closes #", "closes #"),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(body(raw), expected, "{raw:?}");
    }
}

#[test]
fn a_reference_starting_a_line_is_no_heading() {
    // Arrange: `# 12` alone, in a block quote, or in a list is a heading.
    let cases = [
        ("#3 first", "\\# 3 first"),
        ("Fixes\n#13", "Fixes\n\\# 13"),
        ("> #4", "> \\# 4"),
        ("- #5", "- \\# 5"),
        ("1. #6", "1. \\# 6"),
        ("# Heading", "# Heading"),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(body(raw), expected, "{raw:?}");
    }
}

#[test]
fn bodies_break_issue_urls_anywhere_and_keep_other_urls() {
    // Arrange: issue and pull request URLs link into their timelines, with
    // a scheme or a `www.` that GFM links again.
    let cases = [
        (
            "Fixes https://github.com/o/r/issues/15 now",
            "Fixes github.com/o/r/issues/15 now",
        ),
        (
            "|fixes https://github.com/o/r/issues/16|x|",
            "|fixes github.com/o/r/issues/16|x|",
        ),
        (
            "see https://github.com/o/r/pull/7#discussion",
            "see github.com/o/r/pull/7#discussion",
        ),
        (
            "see https://www.github.com/o/r/issues/1",
            "see github.com/o/r/issues/1",
        ),
        (
            "see www.github.com/o/r/issues/2",
            "see github.com/o/r/issues/2",
        ),
        (
            "see https://gitlab.com/g/p/-/merge_requests/3",
            "see gitlab.com/g/p/-/merge_requests/3",
        ),
        (
            "see https://example.com/page",
            "see https://example.com/page",
        ),
        (
            "awww.github.com/o/r/issues/4",
            "awww.github.com/o/r/issues/4",
        ),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(body(raw), expected, "{raw:?}");
    }
}

#[test]
fn bodies_keep_no_markup_images_or_reference_definitions() {
    // Arrange: tags and comments, which stay visible, text that looks like
    // a tag, character references, images inline, escaped, through a tag,
    // and by reference, link reference definitions anywhere, and GitLab
    // quick actions.
    let cases = [
        ("a <b>bold</b> word", "a < b>bold< /b> word"),
        ("<script>alert(1)</script>", "< script>alert(1)< /script>"),
        ("<<b>img src=x onerror=y>", "<< b>img src=x onerror=y>"),
        (
            "<!-- hidden @alice -->shown",
            "< !-- hidden @ alice -->shown",
        ),
        ("Vec<String> and a < b > c", "Vec< String> and a < b > c"),
        ("&lt;img src=x&gt;", "& lt;img src=x& gt;"),
        ("&#64;alice", "& # 64;alice"),
        (
            "x ![logo](https://e.example/l.png) y",
            "x !\\[logo](https://e.example/l.png) y",
        ),
        (
            "!<b>[x](https://e.example/p.png)",
            "!< b>[x](https://e.example/p.png)",
        ),
        (
            "![a\\]](https://e.example/p.png)",
            "!\\[a\\]](https://e.example/p.png)",
        ),
        (
            "![x]\n\n[x]: https://e.example/p.png",
            "!\\[x]\n\n[x]\\: https://e.example/p.png",
        ),
        ("   [label]: u \"hidden\"", "   [label]\\: u \"hidden\""),
        ("> [x]: u \"hidden\"", "> [x]\\: u \"hidden\""),
        ("[\nx\n]: u", "[\nx\n]\\: u"),
        ("/merge\n  /close\na /b", "\\/merge\n  \\/close\na /b"),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(body(raw), expected, "{raw:?}");
    }
}

#[test]
fn bodies_close_open_fences_and_render_diagrams_as_code() {
    // Arrange: open fences, diagram fences at the top level and in
    // containers, a backtick line that is no fence, and a fence a list item
    // already closes.
    let cases = [
        ("```rust\nlet x = 1;", "```rust\nlet x = 1;\n```"),
        ("~~~~\nopen", "~~~~\nopen\n~~~~"),
        ("```mermaid\ngraph TD\n```", "```\ngraph TD\n```"),
        ("~~~GeoJSON x\n{}\n~~~", "~~~\n{}\n~~~"),
        ("```\na\n```\n```math\nx", "```\na\n```\n```\nx\n```"),
        ("````\n```\nstill code", "````\n```\nstill code\n````"),
        ("```\ncode\n  ```", "```\ncode\n  ```"),
        ("> ```mermaid\n> x\n> ```", "> ```\n> x\n> ```"),
        ("- ~~~mermaid\n  x", "- ~~~\n  x"),
        ("1. ```stl\n   x", "1. ```\n   x"),
        ("2) ~~~math\n   x", "2) ~~~\n   x"),
        ("2024 ```mermaid", "2024 ```mermaid"),
        ("```x`\ntext", "```x`\ntext"),
        ("- a\n  ~~~\n  code\n\nafter", "- a\n  ~~~\n  code\n\nafter"),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(body(raw), expected, "{raw:?}");
    }
}

#[test]
fn bodies_drop_hidden_characters_trailing_space_and_extra_blank_lines() {
    // Arrange
    let raw = "First\u{200b} line\u{202e}   here  \r\n\r\n\r\n\tSecond\u{0} line  \rThird\n\n";

    // Act, Assert
    assert_eq!(body(raw), "First line   here\n\n Second line\nThird");
}

#[test]
fn bodies_stop_at_their_bound_with_an_open_fence_closed_within_it() {
    // Arrange
    let long = "word ".repeat(FORGE_MARKDOWN_MAX_CHARS);
    let fenced = format!("```\n{}", "z".repeat(FORGE_MARKDOWN_MAX_CHARS * 2));

    // Act
    let bounded = body(&long);
    let closed = body(&fenced);

    // Assert
    assert!(bounded.chars().count() <= FORGE_MARKDOWN_MAX_CHARS);
    assert!(closed.chars().count() <= FORGE_MARKDOWN_MAX_CHARS);
    assert!(closed.ends_with("\n```"), "the fence is closed");
}

/// Every hostile string the reviews of the cleaners named.
const HOSTILE: [&str; 44] = [
    "#https://12/issues/1",
    "#www.12/pull/3",
    "GH-https://12/issues/1",
    "1https://forge.example/o/r/issues/5",
    "\\@alice",
    "@a@alice",
    "Fixes #1@alice",
    "|fixes https://github.com/o/r/issues/1|x|",
    "Fixes\n#12",
    "Fixes         \n#12",
    "Fixes         #12",
    "[Fixes](https://example.com) #12",
    "octo/repo\\#12",
    "\\Fixes #12",
    "`Fixes #12` in parser",
    "Implements #12 Closing #13 GH-14",
    "!<b>[x](https://e.example/p.png)",
    "![a\\]](https://e.example/p.png)",
    "![x]\n\n[x]: https://e.example/p.png",
    "[x]: u \"hidden text\"",
    "> [x]: u \"hidden\"",
    "[\nx\n]: u",
    "~~~mermaid\ngraph",
    "> ```mermaid\n> x",
    "- ~~~mermaid\n  x",
    "```x`\ntext",
    "- a\n  ~~~\n  code\n\nafter",
    "````\n```\nstill code",
    "https://www.github.com/o/r/issues/1",
    "www.github.com/o/r/pull/2",
    "Vec<String>",
    "<!-- hidden @alice -->shown",
    "<<b>img src=x onerror=y>",
    "&lt;img&gt; &#64;a &amp;amp;",
    "/merge\n  /close",
    "#3 first\n> #4\n- #5",
    "@@ivan @-x @",
    "a\u{200b}b\u{202e}c\r\n\r\n\r\nd\t",
    "&<a!<!<?<</",
    "]:]:![![",
    "\\#\\@\\/",
    "GH-gh-1",
    "o/r#1o/r#2",
    "```",
];

/// The body properties every cleaned output keeps.
fn assert_neutral(cleaned: &str, raw: &str) {
    let characters = cleaned.chars().collect::<Vec<_>>();
    for pair in characters.windows(2) {
        let [first, second] = [pair[0], pair[1]];
        let broken = match first {
            '@' => second.is_ascii_alphanumeric(),
            '#' => second.is_ascii_digit(),
            '!' => second == '[',
            '<' => second.is_ascii_alphabetic() || "/!?".contains(second),
            ']' => second == ':',
            _ => false,
        };
        assert!(!broken, "{first}{second} in {cleaned:?} from {raw:?}");
    }
}

/// Asserts that cleaning `raw` as a body twice changes nothing and leaves
/// nothing hostile.
fn assert_body_settles(raw: &str) {
    let once = body(raw);
    assert_eq!(body(&once), once, "{raw:?}");
    assert_neutral(&once, raw);
}

/// Asserts that cleaning `raw` as a title twice changes nothing and leaves
/// no backtick, mention, or reference.
fn assert_title_settles(raw: &str) {
    let once = title(raw);
    assert_eq!(title(&once), once, "{raw:?}");
    assert!(!once.contains('`'), "{raw:?}");
    assert!(
        !once
            .chars()
            .zip(once.chars().skip(1))
            .any(|(first, second)| {
                (first == '@' && second.is_ascii_alphanumeric())
                    || (first == '#' && second.is_ascii_digit())
            }),
        "{once:?} from {raw:?}"
    );
}

/// Each hostile string followed by the next one, so every hostile string
/// stands once before and once after the junction of a pair.
fn neighbouring_pairs() -> impl Iterator<Item = (usize, String)> {
    (0..HOSTILE.len()).map(|index| {
        let first = HOSTILE[index];
        let second = HOSTILE[(index + 1) % HOSTILE.len()];

        (first.chars().count(), format!("{first}{second}"))
    })
}

/// Offsets into a neighbouring pair at which a bound cuts it: at and next
/// to its start and the junction of its two strings.
fn cut_offsets(first_chars: usize) -> std::collections::BTreeSet<usize> {
    (0..=1)
        .chain(first_chars.saturating_sub(1)..=first_chars + 1)
        .collect()
}

#[test]
fn cleaning_twice_changes_nothing_for_every_hostile_string_and_pairing() {
    // Arrange: every hostile string, and every ordered pair of them, joined
    // directly and across a line break.
    let mut corpus = HOSTILE.iter().map(ToString::to_string).collect::<Vec<_>>();
    for first in HOSTILE {
        for second in HOSTILE {
            corpus.push(format!("{first}{second}"));
            corpus.push(format!("{first}\n{second}"));
        }
    }

    for raw in &corpus {
        // Act, Assert
        assert_body_settles(raw);
        assert_title_settles(raw);
    }
}

/// Asserts that every neighbouring pair after `prefix`, cut by the output
/// bound at and next to its start and its junction, settles. The pairings
/// and the plain cases cover every other combination; a cut elsewhere in a
/// string splits it as one of these does.
fn assert_output_cuts_settle(prefix: &str) {
    let mut corpus = std::collections::BTreeSet::new();
    for (first_chars, pair) in neighbouring_pairs() {
        for offset in cut_offsets(first_chars) {
            let filler = "w".repeat(FORGE_MARKDOWN_MAX_CHARS - offset);
            corpus.insert(format!("{prefix}{filler}{pair}"));
        }
    }

    for raw in &corpus {
        assert_body_settles(raw);
    }
}

#[test]
fn a_body_cut_at_its_output_bound_leaves_nothing_hostile() {
    // Arrange, Act, Assert
    assert_output_cuts_settle("");
}

#[test]
fn a_fenced_body_cut_at_its_output_bound_leaves_nothing_hostile() {
    // Arrange, Act, Assert: the closing fence must fit within the bound.
    assert_output_cuts_settle("```\n");
}

#[test]
fn a_body_cut_at_its_input_bound_leaves_nothing_hostile() {
    // Arrange: hidden characters fill up to the input bound, so the text it
    // cuts at and next to each pair's start and junction is what remains
    // visible.
    let mut corpus = std::collections::BTreeSet::new();
    for (first_chars, pair) in neighbouring_pairs() {
        for offset in cut_offsets(first_chars) {
            let filler = "\u{200b}".repeat(FORGE_MARKDOWN_MAX_CHARS * 4 - offset);
            corpus.insert(format!("{filler}{pair}"));
        }
    }

    for raw in &corpus {
        // Act, Assert
        assert_body_settles(raw);
    }
}

#[test]
fn a_title_cut_at_either_bound_leaves_nothing_hostile() {
    // Arrange: each neighbouring pair cut by the title's output and input
    // bounds near its start and near its junction.
    let mut corpus = std::collections::BTreeSet::new();
    for (first_chars, pair) in neighbouring_pairs() {
        for offset in cut_offsets(first_chars) {
            for bound in [FORGE_TITLE_MAX_CHARS, FORGE_TITLE_MAX_CHARS * 4] {
                corpus.insert(format!("{}{pair}", "w".repeat(bound - offset)));
            }
        }
    }

    for raw in &corpus {
        // Act, Assert
        assert_title_settles(raw);
    }
}

#[test]
fn hostile_input_costs_bounded_work() {
    // Arrange: a megabyte of each pattern that a rescan per occurrence
    // would make quadratic.
    let inputs = [
        "![".repeat(500_000),
        "<a".repeat(500_000),
        "fix ".repeat(250_000),
        "@".repeat(1_000_000),
        "o/r#1".repeat(200_000),
        "#1".repeat(500_000),
        "]:".repeat(500_000),
        format!("{}/issues/1", "www.".repeat(250_000)),
        format!("{}/pull/1", "https://".repeat(125_000)),
    ];

    for raw in inputs {
        // Act
        let started = Instant::now();
        let cleaned = (body(&raw), title(&raw));
        let elapsed = started.elapsed();

        // Assert
        assert!(cleaned.0.chars().count() <= FORGE_MARKDOWN_MAX_CHARS);
        assert!(
            elapsed < Duration::from_millis(500),
            "{elapsed:?} for {:?}",
            &raw[..8]
        );
    }
}

#[test]
fn a_commit_message_breaks_mentions_and_references_as_plain_text() {
    // Arrange: Git renders no Markdown, so only references are broken.
    let cases = [
        ("Add the parser", "Add the parser"),
        (
            "Fix #12 for @alice\n\nCloses\n#13, see GH-14 and\nhttps://github.com/o/r/issues/15",
            "Fix # 12 for @ alice\n\nCloses\n# 13, see GH- 14 and\ngithub.com/o/r/issues/15",
        ),
        (
            "Use `cargo`\n\n# Heading kept\n<b>kept</b> ![kept](u)",
            "Use 'cargo'\n\n# Heading kept\n<b>kept</b> ![kept](u)",
        ),
        (
            "a\u{200b}b \r\n\r\n\r\n\tbody  \n\n\n\nmore\n\n",
            "ab\n\n body\n\nmore",
        ),
        ("\u{200b}\n\nReal subject\nbody", "Real subject\n\nbody"),
    ];

    for (raw, expected) in cases {
        // Act, Assert
        assert_eq!(
            clean_forge_commit_message(raw).as_deref(),
            Some(expected),
            "{raw:?}"
        );
    }
}

#[test]
fn a_commit_message_with_nothing_left_says_so() {
    // Arrange, Act, Assert
    for raw in ["", "  \n\t\n", "\u{200b}\n\u{202e}"] {
        assert_eq!(clean_forge_commit_message(raw), None, "{raw:?}");
    }
}

/// One of the forge text cleaners.
type Cleaner = fn(&str) -> Option<String>;

/// Whether `text` still holds a mention, an issue reference, a `GH-`
/// reference, or an issue URL with its scheme or `www.` where a forge would
/// read it.
fn holds_a_reference(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let characters = text.chars().collect::<Vec<_>>();
    lower.char_indices().enumerate().any(|(index, (byte, _))| {
        let next = characters.get(index + 1).copied();
        let after_word = index > 0 && characters[index - 1].is_ascii_alphanumeric();
        let after_letter = index > 0 && characters[index - 1].is_ascii_alphabetic();
        let rest = &lower[byte..];
        let token = rest
            .split(|character: char| character.is_whitespace() || "<>()[]|`\"'".contains(character))
            .next()
            .unwrap_or_default();
        let scheme = ["https://", "http://"]
            .iter()
            .find(|scheme| token.starts_with(**scheme))
            .map_or(0, |scheme| scheme.len());
        let prefix = scheme
            + if token[scheme..].starts_with("www.") {
                4
            } else {
                0
            };
        let issue_url = prefix > 0
            && ["/issues/", "/pull/", "/pulls/", "/merge_requests/"]
                .iter()
                .any(|segment| {
                    token[prefix..]
                        .split(segment)
                        .skip(1)
                        .any(|after| after.starts_with(|first: char| first.is_ascii_digit()))
                });
        (characters[index] == '@' && next.is_some_and(|next| next.is_ascii_alphanumeric()))
            || (characters[index] == '#' && next.is_some_and(|next| next.is_ascii_digit()))
            || (!after_word
                && rest.starts_with("gh-")
                && rest[3..].starts_with(|first: char| first.is_ascii_digit()))
            || (!after_letter && issue_url)
    })
}

#[test]
fn every_combination_of_reference_tokens_cleans_to_a_fixed_point_without_one() {
    // Arrange: every sequence of four tokens a reference or an issue URL is
    // made of, through every cleaner.
    const TOKENS: [&str; 10] = [
        "#", "GH-", "@", "1", "https://", "www.", "/issues/", " ", "\n", "x",
    ];
    let cleaners: [(&str, Cleaner); 3] = [
        ("title", clean_forge_title),
        ("markdown", clean_forge_markdown),
        ("commit", clean_forge_commit_message),
    ];
    let mut inputs = Vec::new();
    for first in TOKENS {
        for second in TOKENS {
            for third in TOKENS {
                for fourth in TOKENS {
                    inputs.push(format!("{first}{second}{third}{fourth}"));
                }
            }
        }
    }

    for raw in &inputs {
        for (name, clean) in cleaners {
            // Act
            let once = clean(raw).unwrap_or_default();
            let twice = clean(&once).unwrap_or_default();

            // Assert
            assert_eq!(twice, once, "{name}: {raw:?}");
            assert!(!holds_a_reference(&once), "{name}: {raw:?} gave {once:?}");
        }
    }
}

#[test]
fn a_cleaned_commit_message_is_bounded_and_cleans_to_itself() {
    // Arrange: long subjects and bodies, and every hostile string.
    let mut inputs = HOSTILE
        .iter()
        .map(|hostile| format!("Subject {hostile}\n\n{hostile}"))
        .collect::<Vec<_>>();
    inputs.push(format!(
        "{}\n\n{}",
        "s".repeat(FORGE_TITLE_MAX_CHARS * 2),
        "body ".repeat(FORGE_MARKDOWN_MAX_CHARS)
    ));
    inputs.push(format!("Subject\n\n{}", "www.".repeat(4_000)));

    for raw in inputs {
        // Act
        let once = clean_forge_commit_message(&raw).unwrap_or_default();
        let twice = clean_forge_commit_message(&once).unwrap_or_default();

        // Assert
        assert_eq!(twice, once, "{raw:?}");
        assert!(once.chars().count() <= FORGE_MARKDOWN_MAX_CHARS);
        assert!(
            once.lines()
                .next()
                .is_none_or(|subject| subject.chars().count() <= FORGE_TITLE_MAX_CHARS)
        );
        assert!(!holds_a_reference(&once), "{once:?}");
    }
}

#[test]
fn a_commit_message_at_its_bound_is_a_fixed_point() {
    // Arrange: a subject and a body that fill the bound exactly.
    let subject = "Subject";
    let body = "b".repeat(FORGE_MARKDOWN_MAX_CHARS - subject.len() - 2);
    let at_bound = format!("{subject}\n\n{body}");

    // Act
    let cleaned = clean_forge_commit_message(&at_bound);

    // Assert
    assert_eq!(cleaned.as_deref(), Some(at_bound.as_str()));
}

#[test]
fn a_commit_message_cleans_as_its_first_input_characters_do() {
    // Arrange: the cleaner reads a bounded prefix, so a megabyte costs what
    // that prefix costs.
    let raw = format!("Subject\n\n{}", "www.".repeat(250_000));
    let prefix = raw
        .chars()
        .take(FORGE_MARKDOWN_MAX_CHARS * 4)
        .collect::<String>();

    // Act, Assert
    assert_eq!(
        clean_forge_commit_message(&raw),
        clean_forge_commit_message(&prefix)
    );
}

#[test]
fn a_commit_subject_after_leading_whitespace_is_kept() {
    // Arrange: more leading whitespace than a title reads.
    let raw = format!("\u{200b}{}Real subject", " ".repeat(600));

    // Act, Assert
    assert_eq!(
        clean_forge_commit_message(&raw).as_deref(),
        Some("Real subject")
    );
}

/// The pieces references, issue URLs, and markup are built from, which an
/// earlier cleaning step could join by deleting what stands between them.
const FRAGMENTS: [&str; 28] = [
    "h",
    "http",
    "https",
    "https:",
    "https:/",
    "://",
    "//",
    "/",
    "www",
    "www.",
    ".",
    "https://",
    "https://www.",
    "/issues/1",
    "h.co",
    "https://h.co/issues/1",
    "www.h.co/pull/2",
    "#",
    "@",
    "GH-",
    "1",
    " ",
    "\n",
    "\u{200b}",
    "<b>",
    "x",
    "-",
    "https://www.h.co/issues/3",
];

/// The whole issue URL with both a scheme and `www.`, into which a second
/// insertion goes.
const URL: &str = "https://www.h.co/issues/3";

/// The pieces of a scheme, of `www.`, and of markup that a deletion could
/// join, inserted into a whole issue URL before a scheme is inserted again.
const JOINING: [&str; 7] = ["https:", "https:/", "://", "//", "www", "\u{200b}", "<b>"];

/// `fragment` inserted into `into` at every character offset.
fn inserted(into: &str, fragment: &str) -> Vec<String> {
    let characters = into.chars().collect::<Vec<_>>();
    (0..=characters.len())
        .map(|offset| {
            let mut built = characters[..offset].iter().collect::<String>();
            built.push_str(fragment);
            built.extend(&characters[offset..]);
            built
        })
        .collect()
}

/// Every fragment inserted into every other at every offset.
fn single_insertions() -> std::collections::BTreeSet<String> {
    let mut inputs = std::collections::BTreeSet::new();
    for into in FRAGMENTS {
        for fragment in FRAGMENTS {
            inputs.extend(inserted(into, fragment));
        }
    }

    inputs
}

/// A scheme inserted at every offset of the whole issue URL after one
/// joining piece was inserted at every offset of it: depth two.
fn double_insertions() -> std::collections::BTreeSet<String> {
    let mut inputs = std::collections::BTreeSet::new();
    for piece in JOINING {
        for built in inserted(URL, piece) {
            inputs.extend(inserted(&built, "https://"));
        }
    }

    inputs
}

/// Asserts that every cleaner cleans each of `inputs` to a fixed point that
/// holds no reference.
fn assert_all_settle(inputs: &std::collections::BTreeSet<String>) {
    let cleaners: [(&str, Cleaner); 3] = [
        ("title", clean_forge_title),
        ("markdown", clean_forge_markdown),
        ("commit", clean_forge_commit_message),
    ];
    for raw in inputs {
        for (name, clean) in cleaners {
            let once = clean(raw).unwrap_or_default();
            let twice = clean(&once).unwrap_or_default();
            assert_eq!(twice, once, "{name}: {raw:?}");
            assert!(!holds_a_reference(&once), "{name}: {raw:?} gave {once:?}");
        }
    }
}

#[test]
fn a_fragment_inserted_into_another_cleans_to_a_fixed_point_without_a_reference() {
    // Arrange: one fragment inside another at every offset.
    let inputs = single_insertions();

    // Act, Assert
    assert_all_settle(&inputs);
    assert_eq!(inputs.len(), 3_937, "case count");
}

#[test]
fn a_scheme_inserted_into_a_joined_issue_url_cleans_to_a_fixed_point_without_one() {
    // Arrange: depth two, a joining piece and then a scheme inside an issue
    // URL with a scheme and `www.`.
    let inputs = double_insertions();

    // Act, Assert
    assert_all_settle(&inputs);
    assert_eq!(inputs.len(), 4_949, "case count");
}

#[test]
fn a_prefix_split_around_another_cannot_assemble_an_issue_url() {
    // Arrange: a scheme split around a removable one.
    let raw = "see https:https:////github.com/o/r/issues/1";

    // Act
    let cleaned = clean_forge_markdown(raw).unwrap_or_default();

    // Assert
    assert_eq!(cleaned, "see https: //github.com/o/r/issues/1");
    assert_eq!(
        clean_forge_markdown(&cleaned).as_deref(),
        Some(cleaned.as_str())
    );
}
