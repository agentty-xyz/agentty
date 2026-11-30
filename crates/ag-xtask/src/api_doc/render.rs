//! Markdown tables rendered from a committed JSON Schema: the fields of an
//! object, the values of an enum or tagged union, and the requests of a
//! union tagged by their method, each with its description.

use serde_json::Value;

/// Prefix of a reference to a definition of the same document.
const DEFINITION_PREFIX: &str = "#/$defs/";

/// Keywords whose meaning a type cell cannot show, so a schema using one
/// fails instead of rendering a plausible but wrong type.
const UNSUPPORTED: [&str; 6] = [
    "allOf",
    "not",
    "prefixItems",
    "if",
    "patternProperties",
    "contains",
];

/// One property of an object schema: its name, its schema, and whether it
/// is required.
type Property<'schema> = (String, &'schema Value, bool);

/// One value of an enum or union: the value, the schema describing it, and
/// the fields of its branch besides the tag.
type Variant<'schema> = (String, &'schema Value, Vec<Property<'schema>>);

/// Renders the table `renderer` describes for `target`, a definition of
/// `schema` or, when `None`, the schema itself, leaving out the rows named
/// in `omit`.
///
/// # Errors
/// Returns an error for an unknown renderer or definition, a target of
/// the wrong shape, a type a cell cannot show, a table without rows, or an
/// `omit` entry naming no row.
pub(super) fn render(
    renderer: &str,
    schema: &Value,
    target: Option<&str>,
    omit: &[String],
) -> Result<String, String> {
    let node = match target {
        Some(name) => definition(schema, name)?,
        None => schema,
    };
    let name = target.unwrap_or("the schema");
    let (header, rows): (&[&str], Vec<(String, Vec<String>)>) = match renderer {
        "fields" => (
            &["Field", "Type", "Required", "Description"],
            properties(schema, node, name)?
                .into_iter()
                .map(|(field, property, required)| {
                    let row = vec![
                        code(&field)?,
                        type_name(schema, property)
                            .map_err(|error| format!("`{field}`: {error}"))?,
                        if required { "yes" } else { "no" }.to_string(),
                        description(property),
                    ];

                    Ok((field, row))
                })
                .collect::<Result<_, String>>()?,
        ),
        "variants" => (
            &["Value", "Fields", "Description"],
            variants(schema, node, name)?
                .into_iter()
                .map(|(value, branch, fields)| {
                    let row = vec![code(&value)?, names(&fields)?, description(branch)];

                    Ok((value, row))
                })
                .collect::<Result<_, String>>()?,
        ),
        "requests" => (
            &["Method", "Required", "Optional", "Description"],
            variants(schema, node, name)?
                .into_iter()
                .map(|(method, branch, fields)| {
                    let (required, optional): (Vec<_>, Vec<_>) =
                        fields.into_iter().partition(|(_, _, required)| *required);
                    let row = vec![
                        code(&method)?,
                        names(&required)?,
                        names(&optional)?,
                        description(branch),
                    ];

                    Ok((method, row))
                })
                .collect::<Result<_, String>>()?,
        ),
        _ => return Err(format!("unknown renderer `{renderer}`")),
    };

    keyed_table(name, header, rows, omit)
}

/// Lays out `rows`, each keyed by the name `omit` uses, under `header`,
/// leaving out the rows `omit` names.
///
/// # Errors
/// Returns an error for an `omit` entry naming no row of `name`, or when
/// no row is left.
pub(super) fn keyed_table(
    name: &str,
    header: &[&str],
    rows: Vec<(String, Vec<String>)>,
    omit: &[String],
) -> Result<String, String> {
    let unknown: Vec<&String> = omit
        .iter()
        .filter(|omitted| !rows.iter().any(|(key, _)| key == *omitted))
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "`omit` names {unknown:?}, which {name} does not have"
        ));
    }
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .filter(|(key, _)| !omit.contains(key))
        .map(|(_, row)| row)
        .collect();
    if rows.is_empty() {
        return Err(format!("{name} renders no rows"));
    }

    Ok(table(header, &rows))
}

/// Returns the definition `name` of `schema`.
fn definition<'schema>(schema: &'schema Value, name: &str) -> Result<&'schema Value, String> {
    schema
        .get("$defs")
        .and_then(|definitions| definitions.get(name))
        .ok_or_else(|| format!("the schema has no definition `{name}`"))
}

/// Returns the name of the definition `reference` points at.
///
/// # Errors
/// Returns an error for a reference outside the file's `$defs`, or one
/// that does not resolve.
fn reference_name<'reference>(
    schema: &Value,
    reference: &'reference str,
) -> Result<&'reference str, String> {
    let name = reference
        .strip_prefix(DEFINITION_PREFIX)
        .ok_or_else(|| format!("`{reference}` does not point into the file's `$defs`"))?;
    definition(schema, name)?;

    Ok(name)
}

/// Returns each property of `node` named `name` with whether it is
/// required, in declaration order, followed by those of a definition it
/// references, as a flattened struct is described.
///
/// # Errors
/// Returns an error for a reference that does not resolve, a keyword that
/// adds fields a table cannot show, or a required key that is no property.
fn properties<'schema>(
    schema: &'schema Value,
    node: &'schema Value,
    name: &str,
) -> Result<Vec<Property<'schema>>, String> {
    if let Some(keyword) = ["allOf", "oneOf", "anyOf", "patternProperties"]
        .into_iter()
        .find(|keyword| node.get(keyword).is_some())
    {
        return Err(format!(
            "{name} uses `{keyword}`, whose fields a table cannot list"
        ));
    }
    let required: Vec<&str> = node
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut properties: Vec<Property<'schema>> = node
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(field, property)| (field.clone(), property, required.contains(&field.as_str())))
        .collect();
    if let Some(reference) = node.get("$ref").and_then(Value::as_str) {
        let referenced = reference_name(schema, reference)?;
        properties.extend(self::properties(
            schema,
            &schema["$defs"][referenced],
            referenced,
        )?);
    }
    if let Some(missing) = required
        .iter()
        .find(|key| !properties.iter().any(|(field, _, _)| field == *key))
    {
        return Err(format!(
            "{name} requires `{missing}`, which is not one of its properties"
        ));
    }

    Ok(properties)
}

/// Returns the values of `node` with the schema describing each and its
/// other fields: a string `enum`, whose values have no description of their
/// own, or the `oneOf` or `anyOf` branches, each a constant or an object
/// tagged by its first constant property.
fn variants<'schema>(
    schema: &'schema Value,
    node: &'schema Value,
    name: &str,
) -> Result<Vec<Variant<'schema>>, String> {
    if let Some(values) = node.get("enum").and_then(Value::as_array) {
        return Ok(values
            .iter()
            .map(|value| (literal(value), &Value::Null, Vec::new()))
            .collect());
    }
    let branches = node
        .get("oneOf")
        .or_else(|| node.get("anyOf"))
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{name} is neither an enum nor a union"))?;

    branches
        .iter()
        .map(|branch| {
            if let Some(value) = branch.get("const") {
                return Ok((literal(value), branch, Vec::new()));
            }
            let mut fields = properties(schema, branch, name)?;
            let tag = fields
                .iter()
                .position(|(_, property, _)| property.get("const").is_some())
                .ok_or_else(|| format!("a branch of {name} has no constant value"))?;
            let (_, property, _) = fields.remove(tag);

            Ok((literal(&property["const"]), branch, fields))
        })
        .collect()
}

/// Returns the type of `node` as a reader sees it: a referenced definition,
/// a constant, a list of values, alternatives, or a JSON type.
///
/// # Errors
/// Returns an error for a shape a cell cannot show: the `false` schema, an
/// unsupported keyword, a reference that does not resolve, a union with an
/// inline object, or a malformed `type`.
fn type_name(schema: &Value, node: &Value) -> Result<String, String> {
    match node {
        Value::Bool(true) => return Ok("any".to_string()),
        Value::Bool(false) => return Err("the `false` schema accepts nothing".to_string()),
        _ => {}
    }
    if let Some(keyword) = UNSUPPORTED
        .into_iter()
        .find(|keyword| node.get(keyword).is_some())
    {
        return Err(format!("`{keyword}` is not supported"));
    }
    if let Some(reference) = node.get("$ref").and_then(Value::as_str) {
        return Ok(code_span(reference_name(schema, reference)?));
    }
    if let Some(value) = node.get("const") {
        return Ok(code_span(&value.to_string()));
    }
    let alternatives: Vec<String> = if let Some(values) = node.get("enum").and_then(Value::as_array)
    {
        values
            .iter()
            .map(|value| code_span(&value.to_string()))
            .collect()
    } else if let Some(branches) = node
        .get("oneOf")
        .or_else(|| node.get("anyOf"))
        .and_then(Value::as_array)
    {
        branches
            .iter()
            .map(|branch| {
                if branch.get("properties").is_some()
                    || branch.get("type") == Some(&Value::from("object"))
                {
                    return Err(
                        "an inline object in a union needs a definition of its own".to_string()
                    );
                }

                type_name(schema, branch)
            })
            .collect::<Result<_, _>>()?
    } else if let Some(kinds) = node.get("type").and_then(Value::as_array) {
        kinds
            .iter()
            .map(|kind| json_type(schema, node, kind))
            .collect::<Result<_, _>>()?
    } else {
        vec![json_type(
            schema,
            node,
            node.get("type").unwrap_or(&Value::Null),
        )?]
    };

    Ok(alternatives.join(" or "))
}

/// Names the JSON type `kind` of `node`, with the item type of an array and
/// the value type of a map, in parentheses when it has alternatives.
fn json_type(schema: &Value, node: &Value, kind: &Value) -> Result<String, String> {
    let (key, container) = match kind.as_str() {
        Some("array") => ("items", "array"),
        Some("object") => ("additionalProperties", "object"),
        Some(kind) => return Ok(kind.to_string()),
        None if kind.is_null() => return Ok("any".to_string()),
        None => return Err(format!("`type` {kind} is not a type name")),
    };
    let Some(element) = node.get(key).filter(|element| element.is_object()) else {
        return Ok(container.to_string());
    };
    let name = type_name(schema, element)?;
    let name = if name.contains(" or ") {
        format!("({name})")
    } else {
        name
    };

    Ok(match container {
        "array" => format!("array of {name}"),
        _ => format!("map of {name}"),
    })
}

/// Returns a string constant as written, any other constant as JSON.
fn literal(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), ToString::to_string)
}

/// Returns the first paragraph of the description of `node` as one cell
/// line, with rustdoc links unlinked and Markdown escaped for a cell.
fn description(node: &Value) -> String {
    let text = node
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default();

    cell(text.split("\n\n").next().unwrap_or_default())
}

/// Returns the Markdown `text` as one cell line: whitespace collapsed,
/// rustdoc links unlinked, and what would break a cell escaped.
pub(super) fn cell(text: &str) -> String {
    escape(&unlink(
        &text.split_whitespace().collect::<Vec<_>>().join(" "),
    ))
}

/// Joins the names of `fields` as code spans.
fn names(fields: &[Property<'_>]) -> Result<String, String> {
    Ok(fields
        .iter()
        .map(|(name, _, _)| code(name))
        .collect::<Result<Vec<_>, _>>()?
        .join(", "))
}

/// Returns a code span showing `text` exactly, written as `mdformat` writes
/// it, with pipes escaped, since a pipe ends a cell even inside a code
/// span.
///
/// # Errors
/// Returns an error for an empty or multi-line `text`, which no code span
/// in a cell can show.
fn code(text: &str) -> Result<String, String> {
    if text.is_empty() || text.contains(['\n', '\r']) {
        return Err(format!("{text:?} cannot be shown as code in a table cell"));
    }

    Ok(code_span(text))
}

/// Writes the code span whose content is `content` as `mdformat` does:
/// fenced by one backtick more than the longest run inside, with a space
/// on each side when the content holds a backtick, or when it starts and
/// ends with a space that a reader would otherwise lose.
pub(super) fn code_span(content: &str) -> String {
    let content = content.replace('|', "\\|");
    let longest = content
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    if longest > 0 {
        let fence = "`".repeat(longest + 1);
        return format!("{fence} {content} {fence}");
    }
    if content.starts_with(' ') && content.ends_with(' ') && !content.trim().is_empty() {
        return format!("` {content} `");
    }

    format!("`{content}`")
}

/// Turns rustdoc links such as ``[`GraphDirective::MAX_NODES`]``,
/// ``[`Kind`](crate::Kind)``, or ``[`Kind`][crate::Kind]`` into code spans
/// without the `crate::` prefix, since a page has no rustdoc to link; a
/// Markdown link to a web address, a page, or an anchor keeps its brackets.
fn unlink(text: &str) -> String {
    let mut unlinked = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("[`") {
        let Some(close) = rest[start + 2..].find("`]").map(|end| start + 2 + end) else {
            break;
        };
        let after = &rest[close + 2..];
        let inline = after
            .strip_prefix('(')
            .and_then(|link| link.split_once(')'));
        let reference = after
            .strip_prefix('[')
            .and_then(|label| label.split_once(']'));
        let target = match (inline, reference) {
            (Some((destination, remainder)), _) => Some((rust_path(destination), remainder)),
            (None, Some((label, remainder))) => Some((label.contains("::"), remainder)),
            (None, None) => None,
        };
        unlinked.push_str(&rest[..start]);
        if let Some((false, _)) = target {
            unlinked.push_str(&rest[start..close + 2]);
            rest = after;
            continue;
        }
        if unlinked.ends_with('`') {
            unlinked.push(' ');
        }
        unlinked.push_str(&rest[start + 1..=close].replacen("`crate::", "`", 1));
        rest = target.map_or(after, |(_, remainder)| remainder);
    }
    unlinked.push_str(rest);

    unlinked
}

/// Returns whether the link `destination` is a Rust path that rustdoc
/// resolves, not a web address, a page, or an anchor.
fn rust_path(destination: &str) -> bool {
    !destination.is_empty()
        && !destination.contains(['/', '#', ' ', '@'])
        && !destination.contains(".md")
}

/// Escapes every pipe, which would end the cell even inside a code span,
/// and every `<` outside code spans, which would start an HTML tag, keeps
/// the backslash escapes the text already has, and writes each code span
/// as `mdformat` does.
fn escape(text: &str) -> String {
    let mut escaped = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let length = backtick_run(&rest[start..]);
        let after = &rest[start + length..];
        escaped.push_str(&escape_text(&rest[..start]));
        if let Some(end) = closing_fence(after, length) {
            let inner = &after[..end];
            let padded = inner.starts_with(' ') && inner.ends_with(' ') && !inner.trim().is_empty();
            escaped.push_str(&code_span(if padded {
                &inner[1..inner.len() - 1]
            } else {
                inner
            }));
            rest = &after[end + length..];
        } else {
            escaped.push_str(&rest[start..start + length]);
            rest = after;
        }
    }
    escaped.push_str(&escape_text(rest));

    escaped
}

/// Escapes pipes and `<` in text outside code, leaving a character that a
/// backslash already escapes as it is.
fn escape_text(text: &str) -> String {
    let mut escaped = String::new();
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' if characters.peek().is_some_and(char::is_ascii_punctuation) => {
                escaped.push('\\');
                escaped.extend(characters.next());
            }
            '|' => escaped.push_str("\\|"),
            '<' => escaped.push_str("\\<"),
            _ => escaped.push(character),
        }
    }

    escaped
}

/// Returns where a run of exactly `length` backticks starts in `text`.
fn closing_fence(text: &str, length: usize) -> Option<usize> {
    let mut offset = 0;
    while let Some(start) = text[offset..].find('`').map(|start| offset + start) {
        let run = backtick_run(&text[start..]);
        if run == length {
            return Some(start);
        }
        offset = start + run;
    }

    None
}

/// Returns how many backticks `text` starts with.
fn backtick_run(text: &str) -> usize {
    text.len() - text.trim_start_matches('`').len()
}

/// Lays out `rows` under `header` as `mdformat` pads a table: each column
/// as wide as its widest cell, at least three characters. A column after
/// the first that is empty in every row is left out.
fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let header: Vec<String> = header.iter().map(ToString::to_string).collect();
    let kept: Vec<usize> = (0..header.len())
        .filter(|column| *column == 0 || rows.iter().any(|row| !row[*column].is_empty()))
        .collect();
    let lines: Vec<Vec<&String>> = std::iter::once(&header)
        .chain(rows)
        .map(|row| kept.iter().map(|column| &row[*column]).collect())
        .collect();
    let widths: Vec<usize> = (0..kept.len())
        .map(|column| {
            lines
                .iter()
                .map(|line| line[column].chars().count())
                .fold(3, usize::max)
        })
        .collect();
    let line = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
    let padded = |cells: &Vec<&String>| {
        line(
            cells
                .iter()
                .zip(&widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect(),
        )
    };
    let mut text = vec![
        padded(&lines[0]),
        line(widths.iter().map(|width| "-".repeat(*width)).collect()),
    ];
    text.extend(lines[1..].iter().map(padded));

    text.join("\n")
}

#[cfg(test)]
#[path = "render_test.rs"]
mod tests;
