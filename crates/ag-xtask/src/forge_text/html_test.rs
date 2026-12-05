//! Effect reading tests over fragments shaped like GitHub's rendered HTML.

use crate::forge_text::html::{effects, gitlab_effects};

/// No effects.
const NONE: [&str; 0] = [];

fn found(html: &str) -> Vec<&'static str> {
    effects(html, 5, None).into_iter().collect()
}

#[test]
fn plain_text_and_closing_tags_and_comments_have_no_effect() {
    // Assert
    assert_eq!(found("<p>text</p><!-- note --> a < b <br/>"), NONE);
}

#[test]
fn mentions_are_user_or_team_links() {
    // Assert
    assert_eq!(
        found("<a class=\"user-mention notranslate\" href=\"/u\">@u</a>"),
        ["mention"]
    );
    assert_eq!(
        found("<a class='team-mention' href='/t'>@t</a>"),
        ["mention"]
    );
}

#[test]
fn issue_links_are_references_unless_they_point_at_the_fragments_own_pull_request() {
    // Assert
    assert_eq!(
        found(
            "<a class=\"issue-link js-issue-link\" data-url=\"https://github.com/o/r/issues/1\" \
             href=\"x\">#1</a>"
        ),
        ["issue_reference"]
    );
    assert_eq!(
        found("<a class=\"issue-link\" href=\"https://github.com/o/r/pull/9\">#9</a>"),
        ["issue_reference"]
    );
    assert_eq!(
        found("<a class=\"issue-link\" href=\"https://github.com/o/r/pull/5\">#5</a>"),
        NONE
    );
    assert_eq!(found("<a class=\"issue-link\">#x</a>"), ["issue_reference"]);
    assert_eq!(
        found("<a class=\"issue-link\" href=\"/o/r/issues/+5\">x</a>"),
        ["issue_reference"]
    );
    assert_eq!(
        found("<a class=\"issue-link\" href=\"/o/r/commit/5\">x</a>"),
        ["issue_reference"]
    );
}

#[test]
fn other_anchors_are_links_unless_they_are_heading_anchors_or_have_no_target() {
    // Assert
    assert_eq!(found("<a href=\"https://example.com\">x</a>"), ["link"]);
    assert_eq!(found("<a class=\"anchor\" href=\"#x\"></a>"), NONE);
    assert_eq!(found("<a name=\"x\">x</a>"), NONE);
    assert_eq!(found("<a href=\"\">x</a>"), NONE);
    assert_eq!(found("<a href>x</a>"), NONE);
}

#[test]
fn closing_keywords_are_spans() {
    // Assert
    assert_eq!(
        found("<span class=\"issue-keyword\">Closes</span>"),
        ["closes_issue"]
    );
    assert_eq!(found("<span class=\"other\">x</span>"), NONE);
}

#[test]
fn images_are_effects_unless_they_are_emoji() {
    // Assert
    assert_eq!(found("<img src=\"https://example.com/a.png\">"), ["image"]);
    assert_eq!(found("<img class=\"emoji\" src=\"x\">"), NONE);
}

#[test]
fn raw_html_elements_are_effects() {
    // Assert
    assert_eq!(
        found("<DETAILS open><summary>x</summary></DETAILS>"),
        ["html_element"]
    );
    assert_eq!(found("<kbd>x</kbd>"), ["html_element"]);
}

#[test]
fn diagrams_are_code_blocks_of_a_diagram_language_or_typed_renderers() {
    // Assert
    assert_eq!(
        found("<pre lang=\"Mermaid\"><code>x</code></pre>"),
        ["diagram"]
    );
    assert_eq!(found("<pre lang=\"rust\"></pre>"), NONE);
    assert_eq!(found("<pre></pre>"), NONE);
    assert_eq!(found("<section data-type=\"map\"></section>"), ["diagram"]);
}

#[test]
fn math_is_a_math_renderer_or_an_untyped_or_math_typed_element() {
    // Assert
    assert_eq!(found("<math-renderer>x</math-renderer>"), ["math"]);
    assert_eq!(
        found("<math-renderer data-type=\"x\">x</math-renderer>"),
        ["math"]
    );
    assert_eq!(found("<div data-type=\"math\"></div>"), ["math"]);
    assert_eq!(found("<div data-type></div>"), ["math"]);
}

#[test]
fn effects_are_sorted_and_deduplicated() {
    // Act
    let html = "<img src=x><a href=\"/a\">a</a><a href=\"/b\">b</a><b>x</b>";

    // Assert
    assert_eq!(found(html), ["html_element", "image", "link"]);
}

#[test]
fn a_needle_missing_from_the_fragment_is_hidden_text() {
    // Assert
    assert_eq!(
        effects("<p>seen</p>", 5, Some("gone"))
            .into_iter()
            .collect::<Vec<_>>(),
        ["hidden_text"]
    );
    assert!(effects("<p>seen</p>", 5, Some("seen")).is_empty());
    assert!(effects("<p>seen</p>", 5, Some("")).is_empty());
    assert!(effects("<p>seen</p>", 5, None).is_empty());
}

#[test]
fn scanning_survives_odd_attributes_and_cut_off_tags() {
    // Assert
    assert_eq!(found("<a =x href=\"/a\" / >x</a>"), ["link"]);
    assert_eq!(found("<a href=/plain class = 'x y'>x</a>"), ["link"]);
    assert_eq!(found("<a href=\"/a"), ["link"]);
    assert_eq!(found("<a"), NONE);
    assert_eq!(found("<a\u{e9} href=\"/a\">"), Vec::<&str>::new());
}

#[test]
fn tags_inside_comments_and_script_or_style_text_are_not_tags() {
    // Assert
    assert_eq!(found("<!-- <a href=\"/x\">x</a> --><p>x</p>"), NONE);
    assert_eq!(found("<!-- never closed <a href=\"/x\">"), NONE);
    assert_eq!(
        found("<SCRIPT>if (a<b) { '<a href=/x>' }</Script><a href=\"/y\">y</a>"),
        ["html_element", "link"]
    );
    assert_eq!(found("<style>a { }"), ["html_element"]);
}

#[test]
fn character_references_in_attribute_values_are_decoded() {
    // Assert
    assert_eq!(
        effects(
            "<a class=\"issue-link\" href=\"https:&#47;&#x2F;github.com/o/r/issues&#47;5\">#5</a>",
            5,
            None
        )
        .into_iter()
        .collect::<Vec<_>>(),
        NONE
    );
    assert_eq!(
        found("<a class=\"issue-link\" href=\"/o/r/issues&#47;5&amp;x\">x</a>"),
        ["issue_reference"]
    );
    assert_eq!(
        found("<a class=\"user&#45;mention\" href=\"/u\">u</a>"),
        ["mention"]
    );
    assert_eq!(
        found("<a href=\"/x?a=1&b=2&bogus;&#x110000;&#xZZ;&lt;&gt;&quot;&apos;\">x</a>"),
        ["link"]
    );
}

fn found_on_gitlab(html: &str) -> Vec<&'static str> {
    gitlab_effects(html, 5, None).into_iter().collect()
}

#[test]
fn gitlab_users_and_groups_are_mentions() {
    // Assert
    assert_eq!(
        found_on_gitlab(
            "<a class=\"gfm gfm-project_member\" data-reference-type=\"user\" href=\"/u\">@u</a>"
        ),
        ["mention"]
    );
    assert_eq!(
        found_on_gitlab("<a data-reference-type=\"group\" href=\"/g\">@g</a>"),
        ["mention"]
    );
}

#[test]
fn gitlab_references_are_effects_unless_they_point_at_the_fragments_own_merge_request() {
    // Assert
    assert_eq!(
        found_on_gitlab(
            "<a data-reference-type=\"merge_request\" data-iid=\"5\" href=\"x\">!5</a>"
        ),
        NONE
    );
    assert_eq!(
        found_on_gitlab(
            "<a data-reference-type=\"merge_request\" data-iid=\"6\" href=\"x\">!6</a>"
        ),
        ["issue_reference"]
    );
    assert_eq!(
        found_on_gitlab(
            "<a data-reference-type=\"merge_request\" data-iid=\"x\" href=\"x\">!x</a>"
        ),
        ["issue_reference"]
    );
    assert_eq!(
        found_on_gitlab("<a data-reference-type=\"merge_request\" href=\"x\">!</a>"),
        ["issue_reference"]
    );
    assert_eq!(
        found_on_gitlab("<a data-reference-type=\"issue\" data-iid=\"5\" href=\"x\">#5</a>"),
        ["issue_reference"]
    );
    assert_eq!(
        found_on_gitlab("<a data-reference-type=\"commit\" href=\"x\">abc</a>"),
        ["issue_reference"]
    );
}

#[test]
fn gitlab_labels_milestones_and_snippets_only_link() {
    // Assert
    for kind in ["label", "milestone", "snippet"] {
        assert_eq!(
            found_on_gitlab(&format!(
                "<a data-reference-type=\"{kind}\" href=\"x\">~x</a>"
            )),
            NONE,
            "{kind}"
        );
    }
}

#[test]
fn gitlab_plain_anchors_are_links_only_when_they_go_somewhere() {
    // Assert
    assert_eq!(
        found_on_gitlab("<a href=\"https://example.com\">x</a>"),
        ["link"]
    );
    assert_eq!(found_on_gitlab("<a href=\"\">x</a>"), NONE);
    assert_eq!(found_on_gitlab("<a name=\"x\">x</a>"), NONE);
    assert_eq!(
        found_on_gitlab("<a class=\"anchor\" href=\"#x\"></a>"),
        NONE
    );
}

#[test]
fn gitlab_images_and_raw_html_are_effects_but_emoji_are_not() {
    // Assert
    assert_eq!(found_on_gitlab("<img src=\"x\">"), ["image"]);
    assert_eq!(found_on_gitlab("<img class=\"emoji\" src=\"x\">"), NONE);
    assert_eq!(found_on_gitlab("<b>x</b><kbd>y</kbd>"), ["html_element"]);
    assert_eq!(found_on_gitlab("<p><em>x</em><code>y</code></p>"), NONE);
}

#[test]
fn gitlab_math_and_diagram_blocks_are_read_from_their_markers() {
    // Assert
    assert_eq!(
        found_on_gitlab("<span data-math-style=\"inline\">x</span>"),
        ["math"]
    );
    assert_eq!(
        found_on_gitlab("<pre lang=\"math\"><code>x</code></pre>"),
        ["math"]
    );
    for language in [
        "mermaid",
        "PlantUML",
        "graphviz",
        "ditaa",
        "json:table",
        "nomnoml",
    ] {
        assert_eq!(
            found_on_gitlab(&format!("<pre lang=\"{language}\"><code>x</code></pre>")),
            ["diagram"],
            "{language}"
        );
    }
    assert_eq!(
        found_on_gitlab("<pre lang=\"rust\"><code>x</code></pre>"),
        NONE
    );
    assert_eq!(found_on_gitlab("<code lang=\"mermaid\">x</code>"), NONE);
    assert_eq!(
        found_on_gitlab("<pre data-canonical-lang=\"mermaid\" lang=\"text\"><code>x</code></pre>"),
        ["diagram"]
    );
    assert_eq!(
        found_on_gitlab("<pre data-canonical-lang=\"math\"><code>x</code></pre>"),
        ["math"]
    );
    assert_eq!(found_on_gitlab("<pre>x</pre>"), NONE);
}

#[test]
fn gitlab_text_that_must_stay_visible_is_checked_against_the_html() {
    // Assert
    assert_eq!(
        gitlab_effects("<p>kept</p>", 5, Some("kept"))
            .into_iter()
            .collect::<Vec<_>>(),
        NONE
    );
    assert_eq!(
        gitlab_effects("<p>x</p>", 5, Some("kept"))
            .into_iter()
            .collect::<Vec<_>>(),
        ["hidden_text"]
    );
    assert_eq!(
        gitlab_effects("<p>x</p>", 5, Some(""))
            .into_iter()
            .collect::<Vec<_>>(),
        NONE
    );
}
