//! What a fragment of GitHub's rendered HTML shows the forge did with a text:
//! each effect is read from a tag, never from the text that was sent.

use std::collections::{BTreeMap, BTreeSet};

/// Tags that GitHub's own Markdown never writes, so each comes from raw HTML.
const RAW_HTML_TAGS: [&str; 22] = [
    "b", "i", "u", "kbd", "details", "summary", "sub", "sup", "ins", "center", "font", "small",
    "big", "mark", "abbr", "picture", "source", "video", "audio", "iframe", "style", "script",
];

/// Languages of a code block that GitHub renders as a diagram or a map.
const DIAGRAM_LANGUAGES: [&str; 4] = ["mermaid", "geojson", "topojson", "stl"];

/// Languages of a code block that GitLab renders as a diagram or a table.
const GITLAB_DIAGRAM_LANGUAGES: [&str; 6] = [
    "mermaid",
    "plantuml",
    "graphviz",
    "ditaa",
    "json:table",
    "nomnoml",
];

/// The kinds of GitLab reference that only link: no one is notified and
/// nothing is written on the thing they name.
const QUIET_GITLAB_REFERENCES: [&str; 3] = ["label", "milestone", "snippet"];

/// The effects of one fragment GitHub rendered; `own_number` is the pull
/// request the fragment belongs to, whose own reference is no effect, and
/// `needle` is text that must stay visible.
pub(super) fn effects(html: &str, own_number: u64, needle: Option<&str>) -> BTreeSet<&'static str> {
    effects_of(html, needle, |tag| tag.effect(own_number))
}

/// The effects of one fragment GitLab rendered; `own_number` is the merge
/// request the fragment belongs to, whose own reference is no effect.
pub(super) fn gitlab_effects(
    html: &str,
    own_number: u64,
    needle: Option<&str>,
) -> BTreeSet<&'static str> {
    effects_of(html, needle, |tag| tag.gitlab_effect(own_number))
}

fn effects_of(
    html: &str,
    needle: Option<&str>,
    effect: impl Fn(&Tag) -> Option<&'static str>,
) -> BTreeSet<&'static str> {
    let mut found: BTreeSet<&'static str> = tags(html).iter().filter_map(effect).collect();
    if needle.is_some_and(|text| !text.is_empty() && !html.contains(text)) {
        found.insert("hidden_text");
    }

    found
}

/// A start tag with its attributes; a valueless attribute has no value.
struct Tag {
    attributes: BTreeMap<String, Option<String>>,
    name: String,
}

impl Tag {
    fn effect(&self, own_number: u64) -> Option<&'static str> {
        if self.name == "a" {
            return self.anchor_effect(own_number);
        }

        self.keyword_effect()
            .or_else(|| self.image_effect())
            .or_else(|| self.raw_effect())
            .or_else(|| self.diagram_effect())
            .or_else(|| self.math_effect())
    }

    fn anchor_effect(&self, own_number: u64) -> Option<&'static str> {
        if self.has_class("user-mention") || self.has_class("team-mention") {
            return Some("mention");
        }
        if self.has_class("issue-link") {
            let target = self.value("data-url").or_else(|| self.value("href"));
            let own = target.and_then(issue_number) == Some(own_number);

            return (!own).then_some("issue_reference");
        }
        self.link_effect()
    }

    /// What GitLab's rendering of a tag shows: an anchor says what it
    /// references, whether a user, an issue, a merge request, or a commit.
    fn gitlab_effect(&self, own_number: u64) -> Option<&'static str> {
        if self.name != "a" {
            return self
                .image_effect()
                .or_else(|| self.raw_effect())
                .or_else(|| self.gitlab_block_effect());
        }
        let own = self.value("data-iid").and_then(|iid| iid.parse().ok()) == Some(own_number);
        match self.value("data-reference-type") {
            Some("user" | "group") => Some("mention"),
            Some("merge_request") if own => None,
            Some(kind) if QUIET_GITLAB_REFERENCES.contains(&kind) => None,
            Some(_) => Some("issue_reference"),
            None => self.link_effect(),
        }
    }

    fn gitlab_block_effect(&self) -> Option<&'static str> {
        let language = self
            .value("data-canonical-lang")
            .or_else(|| self.value("lang"))
            .unwrap_or_default()
            .to_lowercase();
        if self.attributes.contains_key("data-math-style") || language == "math" {
            return Some("math");
        }

        (self.name == "pre" && GITLAB_DIAGRAM_LANGUAGES.contains(&language.as_str()))
            .then_some("diagram")
    }

    fn link_effect(&self) -> Option<&'static str> {
        let linked = self.value("href").is_some_and(|href| !href.is_empty());

        (linked && !self.has_class("anchor")).then_some("link")
    }

    fn keyword_effect(&self) -> Option<&'static str> {
        (self.name == "span" && self.has_class("issue-keyword")).then_some("closes_issue")
    }

    fn image_effect(&self) -> Option<&'static str> {
        (self.name == "img" && !self.has_class("emoji")).then_some("image")
    }

    fn raw_effect(&self) -> Option<&'static str> {
        RAW_HTML_TAGS
            .contains(&self.name.as_str())
            .then_some("html_element")
    }

    fn diagram_effect(&self) -> Option<&'static str> {
        let language = self.value("lang").unwrap_or_default().to_lowercase();

        (self.name == "pre" && DIAGRAM_LANGUAGES.contains(&language.as_str())).then_some("diagram")
    }

    fn math_effect(&self) -> Option<&'static str> {
        let renderer = self.name == "math-renderer";
        if !renderer && !self.attributes.contains_key("data-type") {
            return None;
        }
        let math = renderer || matches!(self.value("data-type"), None | Some("math"));

        Some(if math { "math" } else { "diagram" })
    }

    fn has_class(&self, class: &str) -> bool {
        self.value("class")
            .is_some_and(|classes| classes.split_whitespace().any(|name| name == class))
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).and_then(Option::as_deref)
    }
}

/// The number an issue or pull request link ends with, such as
/// `https://github.com/o/r/issues/12`.
fn issue_number(target: &str) -> Option<u64> {
    let (head, number) = target.rsplit_once('/')?;
    let issue = head.ends_with("/issues") || head.ends_with("/pull");
    let digits = !number.is_empty() && number.chars().all(|digit| digit.is_ascii_digit());

    if issue && digits {
        number.parse().ok()
    } else {
        None
    }
}

/// The start tags of a fragment, in order. The fragment comes from GitHub's
/// sanitizer, so quotes are balanced; a malformed tag only yields fewer tags.
fn tags(html: &str) -> Vec<Tag> {
    let mut scanner = Scanner {
        position: 0,
        text: html,
    };
    let mut found = Vec::new();
    while let Some(offset) = scanner.rest().find('<') {
        scanner.position += offset + 1;
        if scanner.rest().starts_with("!--") {
            scanner.skip_past("-->");
        } else if let Some(tag) = scanner.tag() {
            if matches!(tag.name.as_str(), "script" | "style") {
                scanner.skip_past(&format!("</{}", tag.name));
            }
            found.push(tag);
        }
    }

    found
}

/// Decodes the character references an attribute value can hold.
fn unescape(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        let entity = tail
            .find(';')
            .and_then(|end| Some((decode_reference(&tail[..end])?, end)));
        if let Some((character, end)) = entity {
            decoded.push(character);
            rest = &tail[end + 1..];
        } else {
            decoded.push('&');
            rest = tail;
        }
    }
    decoded.push_str(rest);

    decoded
}

/// The character a reference names, without its `&` and `;`.
fn decode_reference(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let digits = name.strip_prefix('#')?;
            let code = match digits.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => digits.parse(),
            };

            char::from_u32(code.ok()?)
        }
    }
}

/// A cursor over a fragment.
struct Scanner<'text> {
    position: usize,
    text: &'text str,
}

impl<'text> Scanner<'text> {
    fn rest(&self) -> &'text str {
        &self.text[self.position..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) {
        self.position += self.peek().map_or(0, char::len_utf8);
    }

    fn take_while(&mut self, keep: impl Fn(char) -> bool) -> &'text str {
        let rest = self.rest();
        let length = rest
            .char_indices()
            .find(|(_, character)| !keep(*character))
            .map_or(rest.len(), |(index, _)| index);
        self.position += length;

        &rest[..length]
    }

    /// Moves past the next `marker`, or to the end when there is none.
    fn skip_past(&mut self, marker: &str) {
        let rest = self.rest().to_ascii_lowercase();
        let end = rest
            .find(marker)
            .map_or(rest.len(), |index| index + marker.len());
        self.position += end;
    }

    fn skip_separators(&mut self) {
        self.take_while(|character| character.is_whitespace() || character == '/');
    }

    /// Reads a tag after its `<`, or nothing when it is a comment, a closing
    /// tag, or text.
    fn tag(&mut self) -> Option<Tag> {
        if !self.peek()?.is_ascii_alphabetic() {
            return None;
        }
        let name = self
            .take_while(|character| !character.is_whitespace() && !matches!(character, '/' | '>'))
            .to_ascii_lowercase();

        Some(Tag {
            attributes: self.attributes(),
            name,
        })
    }

    /// Reads attributes up to and including the closing `>`.
    fn attributes(&mut self) -> BTreeMap<String, Option<String>> {
        let mut attributes = BTreeMap::new();
        loop {
            self.skip_separators();
            if matches!(self.peek(), None | Some('>')) {
                self.bump();

                return attributes;
            }
            let name = self
                .take_while(|character| {
                    !character.is_whitespace() && !matches!(character, '=' | '>' | '/')
                })
                .to_ascii_lowercase();
            if name.is_empty() {
                self.bump();
            } else {
                let value = self.value();
                attributes.insert(name, value);
            }
        }
    }

    /// Reads `= value` after an attribute name, quoted or not.
    fn value(&mut self) -> Option<String> {
        self.take_while(char::is_whitespace);
        if self.peek() != Some('=') {
            return None;
        }
        self.bump();
        self.take_while(char::is_whitespace);
        let quote = self
            .peek()
            .filter(|character| matches!(character, '"' | '\''));
        let Some(quote) = quote else {
            return Some(unescape(self.take_while(|character| {
                !character.is_whitespace() && character != '>'
            })));
        };
        self.bump();
        let value = unescape(self.take_while(|character| character != quote));
        self.bump();

        Some(value)
    }
}

#[cfg(test)]
#[path = "html_test.rs"]
mod tests;
