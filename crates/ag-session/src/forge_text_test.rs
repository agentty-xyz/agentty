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
        (
            "Handle a [link](https://e.example/p) & $x$",
            "Handle a [link](https://e.example/p) & $x$",
        ),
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
fn a_title_and_a_commit_message_break_images_tags_and_tilde_fences() {
    // Arrange: GitLab renders the squash and the merge commit of a request as
    // Markdown, so a title and a commit message show no image, element,
    // comment, or fence there. A body breaks the same with escapes.
    let cases: [RuleCase; 6] = [
        (
            "![diagram](https://example.com/a.png)",
            "! [diagram](https://example.com/a.png)",
            "!\\[diagram](https://example.com/a.png)",
            "! [diagram](https://example.com/a.png)",
        ),
        (
            "<img src=\"https://example.com/a.png\">",
            "< img src=\"https://example.com/a.png\">",
            "< img src=\"https://example.com/a.png\">",
            "< img src=\"https://example.com/a.png\">",
        ),
        (
            "<b>bold</b> <!-- c --> <?x?> a < b",
            "< b>bold< /b> < !-- c --> < ?x?> a < b",
            "< b>bold< /b> < !-- c --> < ?x?> a < b",
            "< b>bold< /b> < !-- c --> < ?x?> a < b",
        ),
        (
            "Add Vec<String> and a ~ b ~~ c",
            "Add Vec< String> and a ~ b ~~ c",
            "Add Vec< String> and a ~ b ~~ c",
            "Add Vec< String> and a ~ b ~~ c",
        ),
        (
            "x ~~~ y ~~~~~ z",
            "x \'\'\' y \'\'\'\'\' z",
            "x ~~~ y ~~~~~ z",
            "x \'\'\' y \'\'\'\'\' z",
        ),
        (
            "S\n\n<details>\n![x](u)\n</details>\n$$\nx\n$$",
            "S < details> ! [x](u) < /details> $$ x $$",
            "S\n\n< details>\n!\\[x](u)\n< /details>\n$$\nx\n$$",
            "S\n\n< details>\n! [x](u)\n< /details>\n$$\nx\n$$",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn a_title_and_a_commit_message_break_a_link_reference_definition_wherever_it_stands() {
    // Arrange: GitLab renders a squash commit's subject, then its body, as
    // Markdown, so a subject that reads as a definition vanishes and turns a
    // later `[x]` into a link, also behind a quote or list marker and after a
    // draft marker the title cleaner removes. A body escapes the colon.
    let cases: [RuleCase; 8] = [
        (
            "[x]: https://example.com/a",
            "[x] : https://example.com/a",
            "[x]\\: https://example.com/a",
            "[x] : https://example.com/a",
        ),
        (
            "[ x ]: dest \"hidden\"",
            "[ x ] : dest \"hidden\"",
            "[ x ]\\: dest \"hidden\"",
            "[ x ] : dest \"hidden\"",
        ),
        (
            "> - 1. [x]: dest",
            "> - 1. [x] : dest",
            "> - 1. [x]\\: dest",
            "> - 1. [x] : dest",
        ),
        (
            "[Draft] [x]: dest",
            "[x] : dest",
            "[Draft] [x]\\: dest",
            "[x] : dest",
        ),
        (
            "[a][b]: dest [c]:",
            "[a][b] : dest [c] :",
            "[a][b]\\: dest [c]\\:",
            "[a][b] : dest [c] :",
        ),
        (
            "[x] : dest and ]",
            "[x] : dest and ]",
            "[x] : dest and ]",
            "[x] : dest and ]",
        ),
        (
            "S\n\nuse [x]\n\n[x]: https://example.com/b\n[y]:\n  dest",
            "S use [x] [x] : https://example.com/b [y] : dest",
            "S\n\nuse [x]\n\n[x]\\: https://example.com/b\n[y]\\:\n  dest",
            "S\n\nuse [x]\n\n[x] : https://example.com/b\n[y] :\n  dest",
        ),
        (
            "[x]\u{200b}: dest",
            "[x] : dest",
            "[x]\\: dest",
            "[x] : dest",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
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
    // a scheme or a `www.` that GFM links again, and GitHub links the path
    // of one with no host before it.
    let cases = [
        (
            "Fixes https://github.com/o/r/issues/15 now",
            "Fixes github.com/o/r/issues/ 15 now",
        ),
        (
            "|fixes https://github.com/o/r/issues/16|x|",
            "|fixes github.com/o/r/issues/ 16|x|",
        ),
        (
            "see https://github.com/o/r/pull/7#discussion",
            "see github.com/o/r/pull/ 7#discussion",
        ),
        (
            "see https://www.github.com/o/r/issues/1",
            "see github.com/o/r/issues/ 1",
        ),
        (
            "see www.github.com/o/r/issues/2",
            "see github.com/o/r/issues/ 2",
        ),
        (
            "see https://gitlab.com/g/p/-/merge_requests/3",
            "see gitlab.com/g/p/-/merge_requests/ 3",
        ),
        (
            "see https://example.com/page",
            "see https://example.com/page",
        ),
        (
            "awww.github.com/o/r/issues/4",
            "awww.github.com/o/r/issues/ 4",
        ),
        (
            "see /issues/5 and /Pull/6/files",
            "see /issues/ 5 and /Pull/ 6/files",
        ),
        ("see o/r/discussions/7", "see o/r/discussions/ 7"),
        (
            "see /issues/ 8, /issues/x, issues/9",
            "see /issues/ 8, /issues/x, issues/9",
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
fn bodies_close_open_fences_and_drop_every_info_string() {
    // Arrange: open fences, fences with and without an info string at the
    // top level and in containers, a backtick line that is no fence, and a
    // fence a list item already closes.
    let cases = [
        ("```rust\nlet x = 1;", "```\nlet x = 1;\n```"),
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
        (
            "```suggestion:-0+1\nx\n```\n~~~plantuml\ny",
            "```\nx\n```\n~~~\ny\n~~~",
        ),
        (
            "```\n```rust\nstays content",
            "```\n```rust\nstays content\n```",
        ),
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
const HOSTILE: [&str; 75] = [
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
    "1. ~~~math\n   x",
    "* ```mermaid\n  x",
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
    "see !12 &7 GL-3 gl-4",
    "!!1&&2@@_GL-GL-1",
    "@_x @.y @..z @.@._",
    "[label:x] [LABEL:y] \\[label:z]",
    "https://gitlab.com/g/-/epics/1",
    "https://gitlab.com/g/p/-/work_items/2",
    "https://draft:x/issues/1",
    "Draft: [WIP] wip: (draft) x",
    "fixup! x",
    "SQUASH!y",
    "[skip ci] [CI SKIP] [no_ci] [skip-actions] [actions skip]",
    "[s\u{212a}ip ci] [skip\nci] [[skip ci]]",
    "skip-checks: true",
    "SKIP-CHECKS\n: true",
    "/merge\n  /close\n\\/open",
    "```rust\n~~~mermaid\n```suggestion",
    "\\!1\\&2\\@_",
    "]:[label:x]:skip",
    "skip-ci]-checks:",
    "![x](https://e.example/p.png)",
    "<img src=x onerror=y>",
    "<details><summary>s</summary>\n\n/label ~x\n\n</details>",
    "~~~math\nx^2\n~~~",
    "x ~~~~ y ~~ z ~~~~~~",
    "!<!--![<img",
    "[x]: https://e.example/p\n\nuse [x]",
    "- 1. > [x]: u",
    "[Draft][x]: u [WIP]: [wip]:[y]:",
    "[skip ci]: [issue:1]:[\u{200b}]\u{200b}:",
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
    assert!(!holds_a_reference(cleaned), "{cleaned:?} from {raw:?}");
    assert!(!holds_a_skip_marker(cleaned), "{cleaned:?} from {raw:?}");
    assert!(
        !cleaned
            .lines()
            .any(|line| line.trim_start_matches(' ').starts_with('/')),
        "a quick action in {cleaned:?} from {raw:?}"
    );
}

/// Asserts that cleaning `raw` as a body twice changes nothing and leaves
/// nothing hostile.
fn assert_body_settles(raw: &str) {
    let once = body(raw);
    assert_eq!(body(&once), once, "{raw:?}");
    assert_neutral(&once, raw);
}

/// Asserts that cleaning `raw` as a title twice changes nothing and leaves
/// no backtick, mention, reference, skip marker, or leading draft marker.
fn assert_title_settles(raw: &str) {
    let once = title(raw);
    assert_eq!(title(&once), once, "{raw:?}");
    assert!(!once.contains('`'), "{raw:?}");
    assert!(!holds_a_reference(&once), "{once:?} from {raw:?}");
    assert!(!holds_a_skip_marker(&once), "{once:?} from {raw:?}");
    assert!(!starts_with_draft_marker(&once), "{once:?} from {raw:?}");
    assert!(!holds_markup(&once, false), "{once:?} from {raw:?}");
    assert!(!once.contains("~~~"), "{once:?} from {raw:?}");
}

/// Whether `text` holds an image, `![`, or a `<` that could start an HTML tag
/// or comment, and with `fences`, a code fence with an info string.
fn holds_markup(text: &str, fences: bool) -> bool {
    let characters = text.chars().collect::<Vec<_>>();
    let inline = characters.windows(2).any(|pair| {
        (pair[0] == '<' && (pair[1].is_ascii_alphabetic() || "/!?".contains(pair[1])))
            || (pair[0] == '!' && pair[1] == '[')
            || (pair[0] == ']' && pair[1] == ':')
    });

    inline
        || (fences
            && text.lines().any(|line| {
                let line = line.trim_start_matches(|marker: char| {
                    " >-*+.)".contains(marker) || marker.is_ascii_digit()
                });
                ["```", "~~~"].iter().any(|fence| {
                    line.strip_prefix(fence).is_some_and(|info| {
                        let info = info.trim_start_matches(['`', '~']).trim();

                        !(info.is_empty() || *fence == "```" && info.contains('`'))
                    })
                })
            }))
}

/// Whether `text` starts with a draft marker, or holds a `fixup!` or
/// `squash!`, in any ASCII case.
fn starts_with_draft_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["[draft]", "(draft)", "draft:", "[wip]", "(wip)", "wip:"]
        .iter()
        .any(|marker| lower.starts_with(marker))
        || lower.contains("fixup!")
        || lower.contains("squash!")
}

/// Whether `text` holds a CI skip marker or a `skip-checks:` trailer, in any
/// ASCII case.
fn holds_a_skip_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let bracketed = [
        ("skip", "ci"),
        ("ci", "skip"),
        ("no", "ci"),
        ("skip", "actions"),
        ("actions", "skip"),
    ]
    .iter()
    .any(|(first, second)| {
        [" ", "_", "-", "\n"]
            .iter()
            .any(|separator| lower.contains(&format!("[{first}{separator}{second}]")))
    });
    let trailer = lower.match_indices("skip-checks").any(|(at, found)| {
        lower[at + found.len()..]
            .trim_start_matches(|character: char| character.is_whitespace() && character != '\n')
            .starts_with(':')
    });

    bracketed || trailer
}

/// The `part`th of `parts` interleaved shares of `items`. A test that checks
/// a large corpus checks one share, and one test per share covers the whole
/// corpus, so that no test comes near the slow-test limit however slow the
/// machine that runs it is.
fn share_of<T>(
    items: impl IntoIterator<Item = T>,
    part: usize,
    parts: usize,
) -> impl Iterator<Item = T> {
    items.into_iter().skip(part).step_by(parts)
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

/// Asserts that cleaning twice changes nothing for the `part`th of three
/// shares of every hostile string, and every ordered pair of them, joined
/// directly and across a line break.
fn assert_hostile_pairings_settle(part: usize) {
    // Arrange
    let mut corpus = HOSTILE.iter().map(ToString::to_string).collect::<Vec<_>>();
    for first in HOSTILE {
        for second in HOSTILE {
            corpus.push(format!("{first}{second}"));
            corpus.push(format!("{first}\n{second}"));
        }
    }

    for raw in share_of(&corpus, part, 3) {
        // Act, Assert
        assert_body_settles(raw);
        assert_title_settles(raw);
    }
}

#[test]
fn cleaning_twice_changes_nothing_for_every_hostile_string_and_pairing_part_1() {
    // Arrange, Act & Assert
    assert_hostile_pairings_settle(0);
}

#[test]
fn cleaning_twice_changes_nothing_for_every_hostile_string_and_pairing_part_2() {
    // Arrange, Act & Assert
    assert_hostile_pairings_settle(1);
}

#[test]
fn cleaning_twice_changes_nothing_for_every_hostile_string_and_pairing_part_3() {
    // Arrange, Act & Assert
    assert_hostile_pairings_settle(2);
}

/// Asserts that the `part`th of four shares of the neighbouring pairs after
/// `prefix`, cut by the output bound at and next to the start and the
/// junction of each, settles. The pairings and the plain cases cover every
/// other combination; a cut elsewhere in a string splits it as one of these
/// does.
fn assert_output_cuts_settle(prefix: &str, part: usize) {
    let mut corpus = std::collections::BTreeSet::new();
    for (first_chars, pair) in share_of(neighbouring_pairs(), part, 4) {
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
fn a_body_cut_at_its_output_bound_leaves_nothing_hostile_part_1() {
    // Arrange, Act, Assert
    assert_output_cuts_settle("", 0);
}

#[test]
fn a_body_cut_at_its_output_bound_leaves_nothing_hostile_part_2() {
    // Arrange, Act, Assert
    assert_output_cuts_settle("", 1);
}

#[test]
fn a_body_cut_at_its_output_bound_leaves_nothing_hostile_part_3() {
    // Arrange, Act, Assert
    assert_output_cuts_settle("", 2);
}

#[test]
fn a_body_cut_at_its_output_bound_leaves_nothing_hostile_part_4() {
    // Arrange, Act, Assert
    assert_output_cuts_settle("", 3);
}

#[test]
fn a_fenced_body_cut_at_its_output_bound_leaves_nothing_hostile_part_1() {
    // Arrange, Act, Assert: the closing fence must fit within the bound.
    assert_output_cuts_settle("```\n", 0);
}

#[test]
fn a_fenced_body_cut_at_its_output_bound_leaves_nothing_hostile_part_2() {
    // Arrange, Act, Assert: the closing fence must fit within the bound.
    assert_output_cuts_settle("```\n", 1);
}

#[test]
fn a_fenced_body_cut_at_its_output_bound_leaves_nothing_hostile_part_3() {
    // Arrange, Act, Assert: the closing fence must fit within the bound.
    assert_output_cuts_settle("```\n", 2);
}

#[test]
fn a_fenced_body_cut_at_its_output_bound_leaves_nothing_hostile_part_4() {
    // Arrange, Act, Assert: the closing fence must fit within the bound.
    assert_output_cuts_settle("```\n", 3);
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
            "Fix # 12 for @ alice\n\nCloses\n# 13, see GH- 14 and\ngithub.com/o/r/issues/ 15",
        ),
        (
            "Use `cargo`\n\n# Heading kept\n<b>kept</b> ![kept](u)",
            "Use 'cargo'\n\n# Heading kept\n< b>kept< /b> ! [kept](u)",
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

/// The kinds of a bracketed GitLab reference a cleaner must break.
const BRACKETED_KINDS: [&str; 9] = [
    "label",
    "issue",
    "work_item",
    "epic",
    "cadence",
    "vulnerability",
    "feature_flag",
    "contact",
    "wiki_page",
];

/// Whether `text` still holds a mention, an issue reference, a `GH-` or
/// `GL-` reference, a label reference, or an issue path, which a forge links
/// with or without a scheme, `www.`, or host before it.
fn holds_a_reference(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let characters = text.chars().collect::<Vec<_>>();
    lower.char_indices().enumerate().any(|(index, (byte, _))| {
        let next = characters.get(index + 1).copied();
        let after_word = index > 0 && characters[index - 1].is_ascii_alphanumeric();
        let rest = &lower[byte..];
        let issue_path = [
            "/issues/",
            "/issues/incident/",
            "/pull/",
            "/pulls/",
            "/discussions/",
            "/merge_requests/",
            "/work_items/",
            "/epics/",
        ]
        .iter()
        .any(|segment| {
            rest.strip_prefix(segment)
                .is_some_and(|after| after.starts_with(|first: char| first.is_ascii_digit()))
        });
        let dots = characters[index + 1..]
            .iter()
            .take_while(|character| **character == '.')
            .count();
        let mention = characters[index] == '@'
            && characters.get(index + 1 + dots).is_some_and(|name| {
                name.is_ascii_alphanumeric() || *name == '_' || (dots > 0 && *name == '-')
            });
        mention
            || (characters[index] == '#' && next.is_some_and(|next| next.is_ascii_digit()))
            || (matches!(characters[index], '!' | '&')
                && next.is_some_and(|next| next.is_ascii_digit()))
            || ((rest.starts_with("gl-") || (!after_word && rest.starts_with("gh-")))
                && rest[3..].starts_with(|first: char| first.is_ascii_digit()))
            || BRACKETED_KINDS
                .iter()
                .any(|kind| rest.starts_with(&format!("[{kind}:")))
            || issue_path
    })
}

/// Asserts that every sequence of four tokens a reference or an issue URL is
/// made of, whose first token is in `firsts`, cleans through every cleaner to
/// a fixed point that holds no reference.
fn assert_every_reference_combination_settles(firsts: std::ops::Range<usize>) {
    // Arrange
    const TOKENS: [&str; 10] = [
        "#", "GH-", "@", "1", "https://", "www.", "/issues/", " ", "\n", "x",
    ];
    let cleaners: [(&str, Cleaner); 3] = [
        ("title", clean_forge_title),
        ("markdown", clean_forge_markdown),
        ("commit", clean_forge_commit_message),
    ];
    let mut inputs = Vec::new();
    for first in &TOKENS[firsts] {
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
fn every_combination_of_reference_tokens_cleans_to_a_fixed_point_without_one_part_1() {
    // Arrange, Act & Assert
    assert_every_reference_combination_settles(0..5);
}

#[test]
fn every_combination_of_reference_tokens_cleans_to_a_fixed_point_without_one_part_2() {
    // Arrange, Act & Assert
    assert_every_reference_combination_settles(5..10);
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
        assert!(!holds_markup(&once, true), "{once:?} from {raw:?}");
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
fn assert_all_settle<'a>(inputs: impl IntoIterator<Item = &'a String>) {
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

/// Asserts that the `part`th of three shares of the depth two insertions of
/// a scheme into a joined issue URL settles.
fn assert_scheme_insertions_settle(part: usize) {
    // Arrange: depth two, a joining piece and then a scheme inside an issue
    // URL with a scheme and `www.`.
    let inputs = double_insertions();

    // Act, Assert
    assert_all_settle(share_of(&inputs, part, 3));
    assert_eq!(inputs.len(), 4_949, "case count");
}

#[test]
fn a_scheme_inserted_into_a_joined_issue_url_cleans_to_a_fixed_point_without_one_part_1() {
    // Arrange, Act & Assert
    assert_scheme_insertions_settle(0);
}

#[test]
fn a_scheme_inserted_into_a_joined_issue_url_cleans_to_a_fixed_point_without_one_part_2() {
    // Arrange, Act & Assert
    assert_scheme_insertions_settle(1);
}

#[test]
fn a_scheme_inserted_into_a_joined_issue_url_cleans_to_a_fixed_point_without_one_part_3() {
    // Arrange, Act & Assert
    assert_scheme_insertions_settle(2);
}

#[test]
fn a_prefix_split_around_another_cannot_assemble_an_issue_url() {
    // Arrange: a scheme split around a removable one.
    let raw = "see https:https:////github.com/o/r/issues/1";

    // Act
    let cleaned = clean_forge_markdown(raw).unwrap_or_default();

    // Assert
    assert_eq!(cleaned, "see https: //github.com/o/r/issues/ 1");
    assert_eq!(
        clean_forge_markdown(&cleaned).as_deref(),
        Some(cleaned.as_str())
    );
}

/// A raw text and what the title, body, and commit message cleaners make of
/// it, `""` where one leaves nothing.
type RuleCase = (&'static str, &'static str, &'static str, &'static str);

/// Asserts each case of `cases` through every cleaner, and that each output
/// cleans to itself.
fn assert_rule(cases: &[RuleCase]) {
    for (raw, expected_title, expected_body, expected_commit) in cases {
        // Act
        let cleaned_commit = clean_forge_commit_message(raw).unwrap_or_default();

        // Assert
        assert_eq!(title(raw), *expected_title, "title of {raw:?}");
        assert_eq!(body(raw), *expected_body, "body of {raw:?}");
        assert_eq!(cleaned_commit, *expected_commit, "commit of {raw:?}");
        assert_eq!(title(expected_title), *expected_title, "settled title");
        assert_eq!(body(expected_body), *expected_body, "settled body");
        assert_eq!(
            clean_forge_commit_message(expected_commit).unwrap_or_default(),
            *expected_commit,
            "settled commit"
        );
    }
}

#[test]
fn bang_ampersand_and_gl_references_are_broken_wherever_they_stand() {
    // Arrange: merge request, epic, and `GL-` references, in any case, after
    // any character, through an escape, and the text that is none.
    let cases: [RuleCase; 8] = [
        ("see !12", "see ! 12", "see ! 12", "see ! 12"),
        ("Merge &7", "Merge & 7", "Merge & 7", "Merge & 7"),
        (
            "resolves GL-9 gl-10 Gl-11",
            "resolves GL- 9 gl- 10 Gl- 11",
            "resolves GL- 9 gl- 10 Gl- 11",
            "resolves GL- 9 gl- 10 Gl- 11",
        ),
        ("wow!1 R&2", "wow! 1 R& 2", "wow! 1 R& 2", "wow! 1 R& 2"),
        ("\\!12 \\&7", "\\! 12 \\& 7", "\\! 12 \\& 7", "\\! 12 \\& 7"),
        (
            "Fix!\n!12\n&3",
            "Fix! ! 12 & 3",
            "Fix!\n! 12\n& 3",
            "Fix!\n\n! 12\n& 3",
        ),
        (
            "AGL-1 GL-x GL- !x & ! &",
            "AGL- 1 GL-x GL- !x & ! &",
            "AGL- 1 GL-x GL- !x & ! &",
            "AGL- 1 GL-x GL- !x & ! &",
        ),
        ("(GL-5)[!6]", "(GL- 5)[! 6]", "(GL- 5)[! 6]", "(GL- 5)[! 6]"),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn underscore_and_dot_mentions_are_broken() {
    // Arrange: a name that starts with an underscore, or with dots and then a
    // character, through an escape, and `@` that names nobody.
    let cases: [RuleCase; 6] = [
        ("ping @_bot", "ping @ _bot", "ping @ _bot", "ping @ _bot"),
        (
            "ping @.x and @..y",
            "ping @ .x and @ ..y",
            "ping @ .x and @ ..y",
            "ping @ .x and @ ..y",
        ),
        ("\\@_x a@.b", "\\@ _x a@ .b", "\\@ _x a@ .b", "\\@ _x a@ .b"),
        ("@_ @._", "@ _ @ ._", "@ _ @ ._", "@ _ @ ._"),
        (
            "@. @.. @-x @ @.",
            "@. @.. @-x @ @.",
            "@. @.. @-x @ @.",
            "@. @.. @-x @ @.",
        ),
        (
            "@.-bob @..-x",
            "@ .-bob @ ..-x",
            "@ .-bob @ ..-x",
            "@ .-bob @ ..-x",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn label_references_are_broken_in_any_case_and_through_escapes() {
    // Arrange
    let cases: [RuleCase; 3] = [
        (
            "[label:x] [LABEL:y] \\[Label:z]",
            "[ label:x] [ LABEL:y] \\[ Label:z]",
            "[ label:x] [ LABEL:y] \\[ Label:z]",
            "[ label:x] [ LABEL:y] \\[ Label:z]",
        ),
        (
            "[[label:x]]",
            "[[ label:x]]",
            "[[ label:x]]",
            "[[ label:x]]",
        ),
        (
            "[labels:x] [label x] label:x [lab]",
            "[labels:x] [label x] label:x [lab]",
            "[labels:x] [label x] label:x [lab]",
            "[labels:x] [label x] label:x [lab]",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn bracketed_gitlab_references_are_broken_in_any_case_and_through_escapes() {
    // Arrange: every kind, so a forge links no issue, work item, or epic and
    // a closing keyword closes none, and text that names no kind.
    let cases: [RuleCase; 4] = [
        (
            "Closes [issue:1] [WORK_ITEM:2] \\[Epic:3]",
            "Closes [ issue:1] [ WORK_ITEM:2] \\[ Epic:3]",
            "Closes [ issue:1] [ WORK_ITEM:2] \\[ Epic:3]",
            "Closes [ issue:1] [ WORK_ITEM:2] \\[ Epic:3]",
        ),
        (
            "[cadence:4] [vulnerability:5] [feature_flag:6] [contact:a@b.c] [wiki_page:Home]",
            "[ cadence:4] [ vulnerability:5] [ feature_flag:6] [ contact:a@ b.c] [ wiki_page:Home]",
            "[ cadence:4] [ vulnerability:5] [ feature_flag:6] [ contact:a@ b.c] [ wiki_page:Home]",
            "[ cadence:4] [ vulnerability:5] [ feature_flag:6] [ contact:a@ b.c] [ wiki_page:Home]",
        ),
        (
            "[[issue:7]]",
            "[[ issue:7]]",
            "[[ issue:7]]",
            "[[ issue:7]]",
        ),
        (
            "[issues:8] [issue 9] issue:10 [work_items:11] [note:12]",
            "[issues:8] [issue 9] issue:10 [work_items:11] [note:12]",
            "[issues:8] [issue 9] issue:10 [work_items:11] [note:12]",
            "[issues:8] [issue 9] issue:10 [work_items:11] [note:12]",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn gitlab_incident_links_lose_their_scheme_and_their_number_is_set_off() {
    // Arrange
    let cases: [RuleCase; 2] = [
        (
            "https://gitlab.com/g/p/-/issues/incident/1 and /issues/incident/2",
            "gitlab.com/g/p/-/issues/incident/ 1 and /issues/incident/ 2",
            "gitlab.com/g/p/-/issues/incident/ 1 and /issues/incident/ 2",
            "gitlab.com/g/p/-/issues/incident/ 1 and /issues/incident/ 2",
        ),
        (
            "https://gitlab.com/g/p/-/issues/incident/new",
            "https://gitlab.com/g/p/-/issues/incident/new",
            "https://gitlab.com/g/p/-/issues/incident/new",
            "https://gitlab.com/g/p/-/issues/incident/new",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn gitlab_issue_work_item_and_epic_links_lose_their_scheme() {
    // Arrange: each segment, with a scheme or `www.`, after an escape, and
    // links that name no number.
    let cases: [RuleCase; 5] = [
        (
            "https://gitlab.com/g/p/-/issues/5",
            "gitlab.com/g/p/-/issues/ 5",
            "gitlab.com/g/p/-/issues/ 5",
            "gitlab.com/g/p/-/issues/ 5",
        ),
        (
            "https://gitlab.com/g/p/-/work_items/6 www.gitlab.com/g/p/-/work_items/7",
            "gitlab.com/g/p/-/work_items/ 6 gitlab.com/g/p/-/work_items/ 7",
            "gitlab.com/g/p/-/work_items/ 6 gitlab.com/g/p/-/work_items/ 7",
            "gitlab.com/g/p/-/work_items/ 6 gitlab.com/g/p/-/work_items/ 7",
        ),
        (
            "HTTPS://GitLab.com/groups/g/-/EPICS/8",
            "GitLab.com/groups/g/-/EPICS/ 8",
            "GitLab.com/groups/g/-/EPICS/ 8",
            "GitLab.com/groups/g/-/EPICS/ 8",
        ),
        (
            "\\https://gitlab.com/groups/g/-/epics/9",
            "\\ gitlab.com/groups/g/-/epics/ 9",
            "\\ gitlab.com/groups/g/-/epics/ 9",
            "\\ gitlab.com/groups/g/-/epics/ 9",
        ),
        (
            "https://gitlab.com/groups/g/-/epics/new https://gitlab.com/g/p/-/work_items",
            "https://gitlab.com/groups/g/-/epics/new https://gitlab.com/g/p/-/work_items",
            "https://gitlab.com/groups/g/-/epics/new https://gitlab.com/g/p/-/work_items",
            "https://gitlab.com/groups/g/-/epics/new https://gitlab.com/g/p/-/work_items",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn leading_draft_markers_are_dropped_from_a_title_and_a_subject_only() {
    // Arrange: every marker, in any case, repeated, with and without a space,
    // behind a URL prefix that is removed, and where it is no leading marker.
    let cases: [RuleCase; 8] = [
        (
            "Draft: add parser",
            "add parser",
            "Draft: add parser",
            "add parser",
        ),
        (
            "[DRAFT] (draft) wip: [Wip](WIP)x",
            "x",
            "[DRAFT] (draft) wip: [Wip](WIP)x",
            "x",
        ),
        (
            "Subject\n\nDraft: body\n[WIP] more",
            "Subject Draft: body [WIP] more",
            "Subject\n\nDraft: body\n[WIP] more",
            "Subject\n\nDraft: body\n[WIP] more",
        ),
        (
            "Draft: Subject\n\nDraft: body",
            "Subject Draft: body",
            "Draft: Subject\n\nDraft: body",
            "Subject\n\nDraft: body",
        ),
        (
            "Add Draft: parser, a [WIP] and draft",
            "Add Draft: parser, a [WIP] and draft",
            "Add Draft: parser, a [WIP] and draft",
            "Add Draft: parser, a [WIP] and draft",
        ),
        (
            "Drafting: x, Wipe: y, [Drafts] z",
            "Drafting: x, Wipe: y, [Drafts] z",
            "Drafting: x, Wipe: y, [Drafts] z",
            "Drafting: x, Wipe: y, [Drafts] z",
        ),
        (
            "https://draft:x/issues/1",
            "x/issues/ 1",
            "draft:x/issues/ 1",
            "x/issues/ 1",
        ),
        ("[Draft]\n\nbody", "body", "[Draft]\n\nbody", ""),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn a_title_or_subject_of_draft_markers_alone_leaves_nothing() {
    // Arrange, Act, Assert
    for raw in ["Draft:", "[WIP] (Draft) wip:", "WIP:\u{200b}  "] {
        assert_eq!(clean_forge_title(raw), None, "{raw:?}");
        assert_eq!(clean_forge_commit_message(raw), None, "{raw:?}");
        assert_eq!(clean_forge_commit_message(&format!("{raw}\n\nbody")), None);
    }
}

#[test]
fn a_fixup_or_squash_marker_is_broken_anywhere_in_a_title_or_subject() {
    // Arrange: leading and not, after draft markers, in any case, and in a
    // body, which no forge reads.
    let cases: [RuleCase; 8] = [
        ("fixup! x", "fixup ! x", "fixup! x", "fixup ! x"),
        ("SQUASH! x", "SQUASH ! x", "SQUASH! x", "SQUASH ! x"),
        ("Squash!x", "Squash !x", "Squash!x", "Squash !x"),
        (
            "Draft: [WIP] fixup! Draft: x",
            "fixup ! Draft: x",
            "Draft: [WIP] fixup! Draft: x",
            "fixup ! Draft: x",
        ),
        ("fixup!", "fixup !", "fixup!", "fixup !"),
        (
            "fixup x, a fixup! and squash",
            "fixup x, a fixup ! and squash",
            "fixup x, a fixup! and squash",
            "fixup x, a fixup ! and squash",
        ),
        (
            "Fix x SQUASH!y fixup!! \u{17f}quash!",
            "Fix x SQUASH !y fixup !! \u{17f}quash !",
            "Fix x SQUASH!y fixup!! \u{17f}quash!",
            "Fix x SQUASH !y fixup !! \u{17f}quash !",
        ),
        (
            "S\n\nfixup! in the body",
            "S fixup ! in the body",
            "S\n\nfixup! in the body",
            "S\n\nfixup! in the body",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn a_line_leading_slash_is_escaped_in_a_body_and_a_commit_body_only() {
    // Arrange: a quick action, an indented one, a path, an escaped one, and a
    // slash in the subject.
    let cases: [RuleCase; 5] = [
        (
            "/merge\n  /close\na /b",
            "/merge /close a /b",
            "\\/merge\n  \\/close\na /b",
            "/merge\n\n  \\/close\na /b",
        ),
        (
            "Subject\n\n/usr/bin\n/ x",
            "Subject /usr/bin / x",
            "Subject\n\n\\/usr/bin\n\\/ x",
            "Subject\n\n\\/usr/bin\n\\/ x",
        ),
        (
            "Subject\n\n\\/usr/bin",
            "Subject \\/usr/bin",
            "Subject\n\n\\/usr/bin",
            "Subject\n\n\\/usr/bin",
        ),
        (
            "Fix /usr/bin and a/b",
            "Fix /usr/bin and a/b",
            "Fix /usr/bin and a/b",
            "Fix /usr/bin and a/b",
        ),
        (
            "S\n\n> /merge\n- /close\n",
            "S > /merge - /close",
            "S\n\n> /merge\n- /close",
            "S\n\n> /merge\n- /close",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn a_fence_in_a_body_loses_its_info_string_wherever_it_stands() {
    // Arrange: every kind of info string, in every container and with every
    // marker, and a line that is no fence.
    let cases: [RuleCase; 4] = [
        (
            "~~~rust\ncode\n~~~",
            "'''rust code '''",
            "~~~\ncode\n~~~",
            "'''rust\n\ncode\n~~~",
        ),
        (
            "~~~json:table {x}\nbody\n~~~\n~~~suggestion:-0+1\nx\n~~~",
            "'''json:table {x} body ''' '''suggestion:-0+1 x '''",
            "~~~\nbody\n~~~\n~~~\nx\n~~~",
            "'''json:table {x}\n\nbody\n~~~\n~~~\nx\n~~~",
        ),
        ("~~~ a`b", "''' a'b", "~~~\n~~~", "''' a'b"),
        (
            "S\n\n```mermaid\ngraph TD\n```\n> ~~~math\n> x",
            "S '''mermaid graph TD ''' > '''math > x",
            "S\n\n```\ngraph TD\n```\n> ~~~\n> x",
            "S\n\n```\ngraph TD\n```\n> ~~~\n> x",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

#[test]
fn a_fence_loses_its_info_string_in_every_container_and_marker() {
    // Arrange
    let containers = ["", " ", "   ", "> ", "- ", "1. ", "10) ", "> - ", "  >  "];
    let markers = ["```", "~~~", "````", "~~~~~"];
    let infos = [
        "rust",
        "mermaid",
        "MATH",
        "geojson x",
        "suggestion:-1+1",
        "plantuml",
        "json:table",
        "{.a #b}",
        " spaced ",
    ];

    for container in containers {
        for marker in markers {
            for info in infos {
                let raw = format!("{container}{marker}{info}\nx\n{container}{marker}");

                // Act
                let cleaned = body(&raw);

                // Assert
                let first = cleaned.lines().next().unwrap_or_default();
                assert_eq!(first, format!("{container}{marker}").trim_end(), "{raw:?}");
                assert_eq!(body(&cleaned), cleaned, "{raw:?}");
            }
        }
    }
}

#[test]
fn ci_skip_markers_are_broken_in_any_case_and_through_escapes() {
    // Arrange: every marker, any case, every gap, an escape, a newline in the
    // gap, a Kelvin sign, several in a row, a trailer, and text that is none.
    let cases: [RuleCase; 11] = [
        (
            "ci: x [skip ci]",
            "ci: x [ skip ci]",
            "ci: x [ skip ci]",
            "ci: x [ skip ci]",
        ),
        (
            "[CI SKIP] [No Ci] [SKIP ACTIONS] [Actions Skip]",
            "[ CI SKIP] [ No Ci] [ SKIP ACTIONS] [ Actions Skip]",
            "[ CI SKIP] [ No Ci] [ SKIP ACTIONS] [ Actions Skip]",
            "[ CI SKIP] [ No Ci] [ SKIP ACTIONS] [ Actions Skip]",
        ),
        (
            "[skip_ci] [ci-skip] [no-ci] [skip_actions]",
            "[ skip_ci] [ ci-skip] [ no-ci] [ skip_actions]",
            "[ skip_ci] [ ci-skip] [ no-ci] [ skip_actions]",
            "[ skip_ci] [ ci-skip] [ no-ci] [ skip_actions]",
        ),
        (
            "\\[skip ci] [[skip ci]]",
            "\\[ skip ci] [[ skip ci]]",
            "\\[ skip ci] [[ skip ci]]",
            "\\[ skip ci] [[ skip ci]]",
        ),
        (
            "[s\u{212a}ip ci] [\u{17f}kip ci]",
            "[ s\u{212a}ip ci] [ \u{17f}kip ci]",
            "[ s\u{212a}ip ci] [ \u{17f}kip ci]",
            "[ s\u{212a}ip ci] [ \u{17f}kip ci]",
        ),
        (
            "S\n\nfoo [skip\nci]",
            "S foo [ skip ci]",
            "S\n\nfoo [ skip\nci]",
            "S\n\nfoo [ skip\nci]",
        ),
        (
            "skip-checks: true",
            "skip- checks: true",
            "skip- checks: true",
            "skip- checks: true",
        ),
        (
            "S\n\nSKIP-Checks  :true\nSkip-checks\n: x",
            "S SKIP- Checks :true Skip- checks : x",
            "S\n\nSKIP- Checks  :true\nSkip-checks\n: x",
            "S\n\nSKIP- Checks  :true\nSkip-checks\n: x",
        ),
        (
            "[skip ci][ci skip]skip-checks:",
            "[ skip ci][ ci skip]skip- checks:",
            "[ skip ci][ ci skip]skip- checks:",
            "[ skip ci][ ci skip]skip- checks:",
        ),
        (
            "[skip] [ci] [skip ci [skip  ci x] skip-checks skip-check: [skip, ci]",
            "[skip] [ci] [skip ci [skip ci x] skip-checks skip-check: [skip, ci]",
            "[skip] [ci] [skip ci [skip  ci x] skip-checks skip-check: [skip, ci]",
            "[skip] [ci] [skip ci [skip ci x] skip-checks skip-check: [skip, ci]",
        ),
        (
            "[ skip ci] skip- checks:",
            "[ skip ci] skip- checks:",
            "[ skip ci] skip- checks:",
            "[ skip ci] skip- checks:",
        ),
    ];

    // Act, Assert
    assert_rule(&cases);
}

/// The tokens the rules of GitLab references, skip markers, draft markers, and
/// quick actions are made of.
const COMBINATION_TOKENS: [&str; 18] = [
    "!", "&", "GL-", "@", "_", ".", "1", "[", "]", "skip", "ci", "-checks", ":", " ", "\n",
    "Draft:", "fixup", "/",
];

/// Checks that `clean`, the cleaner `name` names, brings every sequence of
/// four tokens that starts with the token at `first` to a fixed point holding
/// no hostile marker. Each first token is a test of its own, so that no test
/// comes near the slow-test limit however slow the machine that runs it is.
fn assert_every_combination_cleans(name: &str, clean: Cleaner, first: usize) {
    let first = COMBINATION_TOKENS[first];
    for second in COMBINATION_TOKENS {
        for third in COMBINATION_TOKENS {
            for fourth in COMBINATION_TOKENS {
                // Arrange
                let raw = format!("{first}{second}{third}{fourth}");

                // Act
                let once = clean(&raw).unwrap_or_default();
                let twice = clean(&once).unwrap_or_default();

                // Assert
                assert_eq!(twice, once, "{name}: {raw:?}");
                assert!(!holds_a_reference(&once), "{name}: {raw:?} gave {once:?}");
                assert!(!holds_a_skip_marker(&once), "{name}: {raw:?} gave {once:?}");
                assert!(!once.contains("]:"), "{name}: {raw:?} gave {once:?}");
                let subject = once.lines().next().unwrap_or_default();
                if name != "markdown" {
                    assert!(!starts_with_draft_marker(subject), "{name}: {raw:?}");
                }
                let quick_action = |line: &str| line.trim_start_matches(' ').starts_with('/');
                // A title and a subject are no quick action; the body lines
                // are.
                let subject_lines = usize::from(name != "markdown");
                assert!(
                    !once.lines().skip(subject_lines).any(quick_action),
                    "{name}: {raw:?} gave {once:?}"
                );
            }
        }
    }
}

/// Defines, in the module `$module`, one test for each first token of
/// `COMBINATION_TOKENS` that checks `$clean`, the cleaner `$label` names.
macro_rules! every_combination_tests {
    ($module:ident, $label:literal, $clean:path) => {
        mod $module {
            use super::*;

            every_combination_tests! {
                @each $label, $clean;
                starting_with_bang = 0,
                starting_with_ampersand = 1,
                starting_with_gl_prefix = 2,
                starting_with_at_sign = 3,
                starting_with_underscore = 4,
                starting_with_dot = 5,
                starting_with_digit = 6,
                starting_with_open_bracket = 7,
                starting_with_close_bracket = 8,
                starting_with_skip = 9,
                starting_with_ci = 10,
                starting_with_checks = 11,
                starting_with_colon = 12,
                starting_with_space = 13,
                starting_with_newline = 14,
                starting_with_draft = 15,
                starting_with_fixup = 16,
                starting_with_slash = 17,
            }
        }
    };
    (@each $label:literal, $clean:path; $($test:ident = $first:literal,)+) => {
        $(
            #[test]
            fn $test() {
                // Arrange, Act & Assert
                assert_every_combination_cleans($label, $clean, $first);
            }
        )+
    };
}

every_combination_tests!(
    every_title_combination_of_rule_tokens_leaves_no_hostile_marker,
    "title",
    clean_forge_title
);
every_combination_tests!(
    every_markdown_combination_of_rule_tokens_leaves_no_hostile_marker,
    "markdown",
    clean_forge_markdown
);
every_combination_tests!(
    every_commit_combination_of_rule_tokens_leaves_no_hostile_marker,
    "commit",
    clean_forge_commit_message
);

#[test]
fn leading_markers_stay_within_the_title_bounds() {
    // Arrange: markers that fill the input bound leave at most what it cuts
    // off of the next one, and markers before a long text leave a title that
    // is cut at its own bound.
    let only_markers = "Draft: ".repeat(FORGE_TITLE_MAX_CHARS);
    let before_text = format!(
        "{}{}",
        "[WIP]".repeat(20),
        "y".repeat(FORGE_TITLE_MAX_CHARS * 2)
    );
    let in_subject = format!("{}\n\nbody", "Draft: ".repeat(FORGE_TITLE_MAX_CHARS));

    // Act
    let commit = clean_forge_commit_message(&in_subject).unwrap_or_default();

    // Assert
    assert_title_settles(&only_markers);
    assert_eq!(title(&only_markers), "Draf");
    assert_eq!(clean_forge_commit_message(&commit), Some(commit.clone()));
    assert_eq!(commit, "Draf\n\nbody");
    assert_eq!(
        title(&before_text),
        "y".repeat(FORGE_TITLE_MAX_CHARS),
        "the bound counts what is kept"
    );
}

#[test]
fn rule_patterns_cost_bounded_work() {
    // Arrange: a megabyte of each pattern that scanning ahead from every
    // occurrence would make quadratic.
    let inputs = [
        format!("@{}", ".".repeat(1_000_000)),
        "@.".repeat(500_000),
        "@..".repeat(333_333),
        format!("[skip{}", " ".repeat(1_000_000)),
        "[skip ".repeat(160_000),
        "[skip".repeat(200_000),
        format!("skip-checks{}", " ".repeat(1_000_000)),
        "skip-checks ".repeat(80_000),
        "!1".repeat(500_000),
        "&1".repeat(500_000),
        "GL-1".repeat(250_000),
        "Draft:".repeat(160_000),
        "[label:".repeat(140_000),
        "fixup!".repeat(160_000),
        "\n/".repeat(500_000),
        format!("{}/epics/1", "https://".repeat(125_000)),
    ];

    for raw in inputs {
        // Act
        let started = Instant::now();
        let cleaned = (body(&raw), title(&raw), clean_forge_commit_message(&raw));
        let elapsed = started.elapsed();

        // Assert
        assert!(cleaned.0.chars().count() <= FORGE_MARKDOWN_MAX_CHARS);
        assert!(cleaned.1.chars().count() <= FORGE_TITLE_MAX_CHARS);
        assert!(
            cleaned
                .2
                .is_none_or(|commit| commit.chars().count() <= FORGE_MARKDOWN_MAX_CHARS)
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "{elapsed:?} for {:?}",
            &raw[..8]
        );
    }
}
