//! Loading of the instruction text that lives in `src/template/`.
//!
//! Every template file ends in one newline. A text that itself ends in a
//! newline is loaded as the whole file; any other text is loaded through
//! [`without_final_newline`], so the text is the file less that newline.

/// Returns `text` without the newline that ends its template file.
///
/// Use it in a constant, as
/// `without_final_newline(include_str!("template/<name>.txt"))`.
///
/// # Panics
///
/// Evaluating it in a constant fails to compile, and calling it panics, when
/// `text` does not end in a newline.
pub(crate) const fn without_final_newline(text: &'static str) -> &'static str {
    let (body, newline) = text.split_at(text.len() - 1);
    assert!(
        newline.as_bytes()[0] == b'\n',
        "template text must end in a newline"
    );

    body
}

#[cfg(test)]
#[path = "template_text_test.rs"]
mod tests;
