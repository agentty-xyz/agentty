//! Markdown tables rendered from Rust source: the public methods of a type,
//! collected from every file of its crate's module tree, with their
//! parameters, results, errors, and the first paragraph of their doc comment.

use proc_macro2::{Span, TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Expr, ExprLit, FnArg, ImplItem, Item, ItemImpl, Lit, Meta, PathArguments,
    ReturnType, Signature, TraitItem, Type, Visibility,
};

use crate::api_doc::block::Block;
use crate::api_doc::module_tree::{ModuleFile, test_only};
use crate::api_doc::render::{cell, code_span, keyed_table};

/// One item of a crate with the file it is in.
type Located<'files> = (&'files str, &'files Item);

/// One public method: its attributes, its signature, and its file.
type Method<'files> = (&'files [Attribute], &'files Signature, &'files str);

/// Renders the `methods` table of `block` from the module tree `files` of
/// its crate.
///
/// # Errors
/// Returns an error for another renderer; a file that is not in the module
/// tree or holds neither the type nor one of its `impl` blocks; a type
/// that is missing or ambiguous; an `impl` block of the type inside a
/// function or a constant; a macro called inside one of its blocks; two
/// methods of one name; a fallible method without an `# Errors` section;
/// or the errors of [`keyed_table`].
pub(super) fn render(block: &Block, files: &[ModuleFile]) -> Result<String, String> {
    if block.renderer != "methods" {
        return Err(format!(
            "unknown renderer `{}` for Rust source",
            block.renderer
        ));
    }
    let target = block
        .target
        .as_deref()
        .ok_or("`methods` names its type after `#`")?;
    if !files.iter().any(|file| file.name == block.source) {
        return Err(format!(
            "{} is not in its crate's module tree: no `mod` declaration reaches it from \
             `src/lib.rs`, `src/main.rs`, or `src/bin/`, or only tests compile it",
            block.source
        ));
    }
    let mut items = Vec::new();
    for file in files {
        collect(&file.name, &file.file.items, &mut items);
    }
    definition(&items, target, &block.source)?;
    for (file, item) in &items {
        let mut nested = NestedImpl {
            target,
            depth: 0,
            line: None,
        };
        nested.visit_item(item);
        if let Some(line) = nested.line {
            return Err(format!(
                "{file}:{line}: an `impl {target}` block inside a function or a constant cannot \
                 be listed; move it to module level"
            ));
        }
    }
    let named = items.iter().any(|(file, item)| {
        *file == block.source
            && (defined_name(item).is_some_and(|(name, _)| name == target)
                || inherent_impl(item, target).is_some())
    });
    if !named {
        return Err(format!(
            "{} holds neither the definition of `{target}` nor one of its `impl` blocks; name the \
             file that does",
            block.source
        ));
    }
    let methods = methods(&items, target)?;
    for (index, (_, signature, file)) in methods.iter().enumerate() {
        if let Some((_, first, first_file)) = methods[..index]
            .iter()
            .find(|(_, other, _)| other.ident == signature.ident)
        {
            return Err(format!(
                "`{target}` has two methods named `{}`, at {first_file}:{} and {file}:{}, as \
                 specialised or `cfg`-gated `impl` blocks write them; a table cannot tell them \
                 apart",
                signature.ident,
                line(first.ident.span()),
                line(signature.ident.span())
            ));
        }
    }
    let rows = methods
        .into_iter()
        .map(|method| Ok((method.1.ident.to_string(), row(method)?)))
        .collect::<Result<Vec<_>, String>>()?;

    keyed_table(
        target,
        &["Method", "Parameters", "Returns", "Errors", "Description"],
        rows,
        &block.omit,
    )
}

/// Adds `items` of the file `name` to `collected`, with the items of every
/// inline module, leaving out what only tests compile.
fn collect<'files>(name: &'files str, items: &'files [Item], collected: &mut Vec<Located<'files>>) {
    for item in items {
        if test_only(attributes(item)) {
            continue;
        }
        match item {
            Item::Mod(module) => {
                if let Some((_, nested)) = &module.content {
                    collect(name, nested, collected);
                }
            }
            _ => collected.push((name, item)),
        }
    }
}

/// Returns the attributes of `item`.
fn attributes(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(item) => &item.attrs,
        Item::Enum(item) => &item.attrs,
        Item::Fn(item) => &item.attrs,
        Item::Impl(item) => &item.attrs,
        Item::Macro(item) => &item.attrs,
        Item::Mod(item) => &item.attrs,
        Item::Static(item) => &item.attrs,
        Item::Struct(item) => &item.attrs,
        Item::Trait(item) => &item.attrs,
        Item::Type(item) => &item.attrs,
        Item::Union(item) => &item.attrs,
        _ => &[],
    }
}

/// Checks that the crate defines `target` once, counting a macro call that
/// writes `struct`, `enum`, `union`, `trait`, or `type` before the name.
///
/// # Errors
/// Returns an error naming where each definition is, or saying that none
/// can be read from source.
fn definition(items: &[Located<'_>], target: &str, source: &str) -> Result<(), String> {
    let places: Vec<String> = items
        .iter()
        .filter_map(|(file, item)| {
            let span = match item {
                Item::Macro(call)
                    if call.ident.is_none() && defines(call.mac.tokens.clone(), target) =>
                {
                    Some(call.mac.path.segments[0].ident.span())
                }
                _ => defined_name(item)
                    .filter(|(name, _)| name == target)
                    .map(|(_, span)| span),
            }?;

            Some(format!("{file}:{}", line(span)))
        })
        .collect();
    match places.len() {
        1 => Ok(()),
        0 => Err(format!(
            "the crate of {source} defines no type or trait named `{target}` that can be read \
             from source; a type a macro writes may not be seen"
        )),
        _ => Err(format!(
            "the crate of {source} defines `{target}` more than once, at {}; a table cannot tell \
             them apart",
            places.join(", ")
        )),
    }
}

/// Returns whether the macro input `tokens` writes `struct`, `enum`,
/// `union`, `trait`, or `type` followed by `target`.
fn defines(tokens: TokenStream, target: &str) -> bool {
    let mut keyword = false;
    for token in tokens {
        match token {
            TokenTree::Ident(identifier) => {
                if keyword && identifier == target {
                    return true;
                }
                keyword = ["struct", "enum", "union", "trait", "type"]
                    .iter()
                    .any(|word| identifier == word);
            }
            TokenTree::Group(group) => {
                if defines(group.stream(), target) {
                    return true;
                }
                keyword = false;
            }
            _ => keyword = false,
        }
    }

    false
}

/// Returns the name a struct, enum, union, trait, or type alias defines,
/// with where it is.
fn defined_name(item: &Item) -> Option<(String, Span)> {
    let identifier = match item {
        Item::Struct(definition) => &definition.ident,
        Item::Enum(definition) => &definition.ident,
        Item::Union(definition) => &definition.ident,
        Item::Trait(definition) => &definition.ident,
        Item::Type(definition) => &definition.ident,
        _ => return None,
    };

    Some((identifier.to_string(), identifier.span()))
}

/// Returns `item` when it is an inherent `impl` block of `target`.
fn inherent_impl<'item>(item: &'item Item, target: &str) -> Option<&'item ItemImpl> {
    match item {
        Item::Impl(block)
            if block.trait_.is_none()
                && type_name(&block.self_ty).is_some_and(|name| name == target) =>
        {
            Some(block)
        }
        _ => None,
    }
}

/// Finds an inherent `impl` block of `target` inside a function body or a
/// block expression, where a module-level reading cannot see it.
struct NestedImpl<'target> {
    target: &'target str,
    depth: usize,
    line: Option<usize>,
}

impl<'ast> Visit<'ast> for NestedImpl<'_> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.depth += 1;
        visit::visit_block(self, block);
        self.depth -= 1;
    }

    fn visit_item_impl(&mut self, block: &'ast ItemImpl) {
        if test_only(&block.attrs) {
            return;
        }
        if self.depth > 0
            && block.trait_.is_none()
            && type_name(&block.self_ty).is_some_and(|name| name == self.target)
        {
            self.line.get_or_insert(line(block.impl_token.span));
        }
        visit::visit_item_impl(self, block);
    }
}

/// Returns the public methods of `target`: those of every inherent `impl`
/// block of the crate, or every method of the trait of that name, default
/// methods included, in file and declaration order, test-only ones left
/// out.
///
/// # Errors
/// Returns an error for a macro called inside one of those blocks, since
/// the methods it generates cannot be read from source.
fn methods<'files>(items: &[Located<'files>], target: &str) -> Result<Vec<Method<'files>>, String> {
    let mut methods = Vec::new();
    let generated = |file: &str, path: &syn::Path| {
        Err(format!(
            "{file}:{}: a block of `{target}` calls `{}!`, whose methods cannot be read from \
             source",
            line(path.segments[0].ident.span()),
            rust(path)
        ))
    };
    for (file, item) in items {
        if let Some(block) = inherent_impl(item, target) {
            for item in &block.items {
                match item {
                    ImplItem::Fn(method)
                        if matches!(method.vis, Visibility::Public(_))
                            && !test_only(&method.attrs) =>
                    {
                        methods.push((method.attrs.as_slice(), &method.sig, *file));
                    }
                    ImplItem::Macro(invocation) => {
                        return generated(file, &invocation.mac.path);
                    }
                    _ => {}
                }
            }
        } else if let Item::Trait(definition) = item
            && definition.ident == target
        {
            for item in &definition.items {
                match item {
                    TraitItem::Fn(method) if !test_only(&method.attrs) => {
                        methods.push((method.attrs.as_slice(), &method.sig, *file));
                    }
                    TraitItem::Macro(invocation) => {
                        return generated(file, &invocation.mac.path);
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(methods)
}

/// Returns the line of `span`, counted from one.
fn line(span: Span) -> usize {
    span.start().line
}

/// Returns the cells of one method.
fn row((attributes, signature, file): Method<'_>) -> Result<Vec<String>, String> {
    let name = signature.ident.to_string();
    let documentation = documentation(attributes);
    let generics = &signature.generics;
    let method = code_span(&format!(
        "{name}{}{}",
        rust(generics),
        generics
            .where_clause
            .as_ref()
            .map_or_else(String::new, |clause| format!(" {}", rust(clause)))
    ));
    let parameters = signature
        .inputs
        .iter()
        .filter_map(|input| match input {
            FnArg::Typed(parameter) => Some(code_span(&format!(
                "{}: {}",
                rust(&parameter.pat),
                rust(&parameter.ty)
            ))),
            FnArg::Receiver(_) => None,
        })
        .collect::<Vec<_>>();
    let (returns, fallible) = match &signature.output {
        ReturnType::Default => ("()".to_string(), false),
        ReturnType::Type(_, output) => match success_type(output) {
            Some(success) => (rust(success), true),
            None => (rust(output.as_ref()), false),
        },
    };
    let errors = section(&documentation, "Errors").filter(|text| !text.is_empty());
    if fallible && errors.is_none() {
        return Err(format!(
            "{file}:{}: `{name}` returns a `Result` but its doc comment has no `# Errors` \
             section, or an empty one",
            line(signature.ident.span())
        ));
    }

    Ok(vec![
        method,
        parameters.join("; "),
        code_span(&returns),
        cell(&errors.unwrap_or_default()),
        cell(&first_paragraph(&documentation)),
    ])
}

/// Returns the name of the type a path type ends in.
fn type_name(kind: &Type) -> Option<String> {
    match kind {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

/// Returns `T` of a `Result<T, ..>` type.
fn success_type(kind: &Type) -> Option<&Type> {
    let Type::Path(path) = kind else {
        return None;
    };
    let segment = path
        .path
        .segments
        .last()
        .filter(|segment| segment.ident == "Result")?;
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };

    arguments.args.iter().find_map(|argument| match argument {
        syn::GenericArgument::Type(success) => Some(success),
        _ => None,
    })
}

/// Returns the text of the `///` comments among `attributes`, one line each.
fn documentation(attributes: &[Attribute]) -> String {
    let mut lines = Vec::new();
    for attribute in attributes {
        if let Meta::NameValue(pair) = &attribute.meta
            && pair.path.is_ident("doc")
            && let Expr::Lit(ExprLit {
                lit: Lit::Str(text),
                ..
            }) = &pair.value
        {
            let line = text.value();
            lines.push(line.strip_prefix(' ').unwrap_or(&line).to_string());
        }
    }

    lines.join("\n")
}

/// Returns the first paragraph of `documentation`, as prose: its lines up
/// to the first blank line or heading.
fn first_paragraph(documentation: &str) -> String {
    let lines: Vec<&str> = documentation
        .lines()
        .take_while(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .collect();

    prose(&lines)
}

/// Returns the lines under the heading named `heading`, at any level, up
/// to the next heading, as prose, without counting a `#` inside a code
/// fence as a heading.
fn section(documentation: &str, heading: &str) -> Option<String> {
    let mut fenced = false;
    let mut found: Option<Vec<&str>> = None;
    for line in documentation.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
        }
        let title = (!fenced && line.starts_with('#'))
            .then(|| line.trim_start_matches('#'))
            .filter(|title| title.starts_with(' '))
            .map(str::trim);
        match (title, found.as_mut()) {
            (Some(_), Some(_)) => break,
            (Some(title), None) if title == heading => found = Some(Vec::new()),
            (None, Some(lines)) => lines.push(line),
            _ => {}
        }
    }

    found.map(|lines| prose(&lines))
}

/// Joins Markdown `lines` into one line of prose, blank lines dropped: the
/// items of a list after each other separated by `; `, everything else by a
/// space.
fn prose(lines: &[&str]) -> String {
    let mut text = String::new();
    let mut in_list = false;
    for line in lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
    {
        let item = ["- ", "* ", "+ "]
            .iter()
            .find_map(|marker| line.strip_prefix(marker))
            .or_else(|| {
                line.split_once(". ")
                    .filter(|(number, _)| {
                        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                    })
                    .map(|(_, rest)| rest)
            });
        let separator = match (text.is_empty(), in_list && item.is_some()) {
            (true, _) => "",
            (false, true) => {
                text.truncate(text.trim_end_matches([',', ';']).len());
                "; "
            }
            (false, false) => " ",
        };
        text.push_str(separator);
        text.push_str(item.unwrap_or(line));
        in_list |= item.is_some();
    }

    text
}

/// Returns the source of `node` with the spacing a reader writes, and
/// without the `crate::` prefix, which names no crate on a page.
fn rust(node: &impl ToTokens) -> String {
    let mut text = node.to_token_stream().to_string();
    for (spaced, written) in [
        (" :: ", "::"),
        (" <", "<"),
        ("< ", "<"),
        (" >", ">"),
        (" ,", ","),
        (" : ", ": "),
        ("& ", "&"),
        ("? ", "?"),
        ("crate::", ""),
    ] {
        text = text.replace(spaced, written);
    }

    text
}

#[cfg(test)]
#[path = "source_test.rs"]
mod tests;
