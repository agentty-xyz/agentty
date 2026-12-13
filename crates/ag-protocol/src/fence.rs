//! Markdown code-fence delimiters sized to safely wrap prompt payloads.

/// Builds a Markdown code-fence delimiter long enough to safely wrap an
/// arbitrary prompt payload.
///
/// Returns a string of backticks whose length exceeds the longest run of
/// consecutive backticks found anywhere in `content`, with a minimum length
/// of three. This prevents a triple-backtick fence from being terminated
/// prematurely when the payload itself contains Markdown fences (for example,
/// when reviewing changes to Markdown or prompt-template files).
pub fn diff_fence(content: &str) -> String {
    let mut max_run = 0usize;
    let mut current_run = 0usize;
    for character in content.chars() {
        if character == '`' {
            current_run += 1;
            if current_run > max_run {
                max_run = current_run;
            }
        } else {
            current_run = 0;
        }
    }

    let fence_length = std::cmp::max(3, max_run + 1);

    "`".repeat(fence_length)
}

/// Labels the text of the file at `path` with its JSON-encoded path and
/// wraps it, without its trailing newlines, in a `text` fence sized by
/// [`diff_fence`], so neither the path nor the text can end the block.
pub fn fenced_file(path: &str, text: &str) -> String {
    let text = text.trim_end_matches('\n');
    let fence = diff_fence(text);

    format!(
        "File {}:\n\n{fence}text\n{text}\n{fence}",
        serde_json::json!(path)
    )
}

#[cfg(test)]
#[path = "fence_test.rs"]
mod tests;
