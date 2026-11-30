//! Markdown tables rendered from a committed JSON Schema.

use serde_json::Value;

/// Renders the table `renderer` describes for `target`, a definition of
/// `schema` or, when `None`, the schema itself.
///
/// # Errors
/// Returns an error for an unknown renderer or definition, a target of
/// the wrong shape, or a table without rows.
pub(super) fn render(
    renderer: &str,
    schema: &Value,
    target: Option<&str>,
) -> Result<String, String> {
    let node = match target {
        Some(name) => schema
            .get("$defs")
            .and_then(|definitions| definitions.get(name))
            .ok_or_else(|| format!("the schema has no definition `{name}`"))?,
        None => schema,
    };
    let name = target.unwrap_or("the schema");
    let (header, rows): (&[&str], Vec<Vec<String>>) = match renderer {
        "variants" => (
            &["Value"],
            variants(node, name)?
                .iter()
                .map(|value| code(value).map(|cell| vec![cell]))
                .collect::<Result<_, _>>()?,
        ),
        _ => return Err(format!("unknown renderer `{renderer}`")),
    };
    if rows.is_empty() {
        return Err(format!("{name} renders no rows"));
    }

    Ok(table(header, &rows))
}

/// Returns the values of `node`: a string `enum`, or the `oneOf` or `anyOf`
/// branches, each a constant.
fn variants(node: &Value, name: &str) -> Result<Vec<String>, String> {
    if let Some(values) = node.get("enum").and_then(Value::as_array) {
        return Ok(values.iter().map(literal).collect());
    }
    let branches = node
        .get("oneOf")
        .or_else(|| node.get("anyOf"))
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{name} is neither an enum nor a union"))?;

    branches
        .iter()
        .map(|branch| {
            branch
                .get("const")
                .map(literal)
                .ok_or_else(|| format!("a branch of {name} has no constant value"))
        })
        .collect()
}

/// Returns a string constant as written, any other constant as JSON.
fn literal(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), ToString::to_string)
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
fn code_span(content: &str) -> String {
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

/// Lays out `rows` under `header` as `mdformat` pads a table: each column
/// as wide as its widest cell, at least three characters.
fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let header: Vec<String> = header.iter().map(ToString::to_string).collect();
    let lines: Vec<&Vec<String>> = std::iter::once(&header).chain(rows).collect();
    let widths: Vec<usize> = (0..header.len())
        .map(|column| {
            lines
                .iter()
                .map(|line| line[column].chars().count())
                .fold(3, usize::max)
        })
        .collect();
    let line = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
    let padded = |cells: &&Vec<String>| {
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
