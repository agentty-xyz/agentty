//! Markdown tables rendered from Rust source: the public methods of a type,
//! collected from every file of its crate's module tree, with how each is
//! called, its parameters, results, errors, and the first paragraph of its
//! doc comment.

use proc_macro2::{Span, TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{
    Attribute, Expr, ExprLit, Fields, FnArg, GenericArgument, Generics, ImplItem, Item, ItemImpl,
    ItemStruct, Lit, Meta, PatType, PathArguments, ReturnType, Safety, Signature, TraitItem, Type,
    TypeParamBound, Visibility,
};

use crate::api_doc::block::Block;
use crate::api_doc::module_tree::{ModuleFile, conditions, test_only};
use crate::api_doc::render::{cell, code_span, keyed_table};
use crate::api_doc::rust_text::{
    generics_text, pattern_text, receiver_text, tokens_text, type_text,
};

/// Suffix of a parameter type whose public fields the table lists.
const REQUEST_SUFFIX: &str = "Request";

/// One item of a crate with the file it is in and the `cfg` conditions of
/// the modules around it.
type Located<'files> = (&'files str, &'files Item, Vec<TokenStream>);

/// One public method: its attributes, its signature, its file, and the
/// `cfg` conditions of the block and modules around it.
type Method<'files> = (
    &'files [Attribute],
    &'files Signature,
    &'files str,
    Vec<TokenStream>,
);

/// Renders the `methods` table of `block` from the module tree `files` of
/// its crate.
///
/// # Errors
/// Returns an error for another renderer; a file that is not in the module
/// tree or holds neither the type nor one of its `impl` blocks; a type
/// that is missing or ambiguous; an `impl` block of the type inside a
/// function or a constant; a macro called inside one of its blocks; two
/// methods of one name; a return type whose error type cannot be told; a
/// fallible method without an `# Errors` section; or the errors of
/// [`keyed_table`].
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
        collect(&file.name, &file.file.items, &file.conditions, &mut items);
    }
    definition(&items, target, &block.source)?;
    for (file, item, _) in &items {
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
    let named = items.iter().any(|(file, item, _)| {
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
    let methods: Vec<Method<'_>> = methods(&items, target)?
        .into_iter()
        .filter(|(attributes, ..)| block.hidden || !hidden(attributes))
        .collect();
    for (index, (_, signature, file, _)) in methods.iter().enumerate() {
        if let Some((_, first, first_file, _)) = methods[..index]
            .iter()
            .find(|(_, other, ..)| other.ident == signature.ident)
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
        .map(|method| Ok((method.1.ident.to_string(), row(method, &items)?)))
        .collect::<Result<Vec<_>, String>>()?;

    keyed_table(
        target,
        &["Method", "Parameters", "Returns", "Errors", "Description"],
        rows,
        &block.omit,
    )
}

/// Adds `items` of the file `name`, under the `cfg` conditions `outer`, to
/// `collected`, with the items of every inline module, leaving out what
/// only tests compile.
fn collect<'files>(
    name: &'files str,
    items: &'files [Item],
    outer: &[TokenStream],
    collected: &mut Vec<Located<'files>>,
) {
    for item in items {
        if test_only(attributes(item)) {
            continue;
        }
        match item {
            Item::Mod(module) => {
                if let Some((_, nested)) = &module.content {
                    let mut inner = outer.to_vec();
                    inner.extend(conditions(&module.attrs));
                    collect(name, nested, &inner, collected);
                }
            }
            _ => collected.push((name, item, outer.to_vec())),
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
        .filter_map(|(file, item, _)| {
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
/// out, each with the `cfg` conditions of its block and modules.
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
            tokens_text(path)
        ))
    };
    for (file, item, outer) in items {
        if let Some(block) = inherent_impl(item, target) {
            let mut around = outer.clone();
            around.extend(conditions(&block.attrs));
            for item in &block.items {
                match item {
                    ImplItem::Fn(method)
                        if matches!(method.vis, Visibility::Public(_))
                            && !test_only(&method.attrs) =>
                    {
                        methods.push((method.attrs.as_slice(), &method.sig, *file, around.clone()));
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
                        let mut around = outer.clone();
                        around.extend(conditions(&definition.attrs));
                        methods.push((method.attrs.as_slice(), &method.sig, *file, around));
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
fn row(
    (attributes, signature, file, around): Method<'_>,
    items: &[Located<'_>],
) -> Result<Vec<String>, String> {
    let name = signature.ident.to_string();
    let documentation = documentation(attributes);
    let generics = &signature.generics;
    let mut method = code_span(&format!("{name}{}", generics_text(generics)));
    let (returned, future) = match &signature.output {
        ReturnType::Default => (None, false),
        ReturnType::Type(_, output) => match future_output(output) {
            Some(awaited) => (Some(awaited), true),
            None => (Some(output.as_ref()), false),
        },
    };
    let mut qualities: Vec<String> = [
        (signature.asyncness.is_some() || future, "async"),
        (signature.constness.is_some(), "const"),
        (matches!(signature.safety, Safety::Unsafe(_)), "unsafe"),
    ]
    .into_iter()
    .filter(|(present, _)| *present)
    .map(|(_, quality)| quality.to_string())
    .collect();
    qualities.extend(
        around
            .into_iter()
            .chain(conditions(attributes))
            .map(|condition| format!("only with `{}`", tokens_text(&condition))),
    );
    if !qualities.is_empty() {
        method = format!("{method} ({})", qualities.join(", "));
    }
    let parameters = signature
        .inputs
        .iter()
        .map(|input| match input {
            FnArg::Receiver(receiver) => code_span(&receiver_text(receiver)),
            FnArg::Typed(parameter) => self::parameter(parameter, generics, items),
        })
        .collect::<Vec<_>>();
    let (success, error) = match returned {
        Some(returned) => outcome(returned, items).map_err(|reason| {
            format!(
                "{file}:{}: `{name}`: {reason}",
                line(signature.ident.span())
            )
        })?,
        None => ("()".to_string(), None),
    };
    let errors = match error {
        Some(error) => {
            let section = section(&documentation, "Errors").filter(|text| !text.is_empty());
            let section = section.ok_or_else(|| {
                format!(
                    "{file}:{}: `{name}` returns a `Result` but its doc comment has no `# Errors` \
                     section, or an empty one",
                    line(signature.ident.span())
                )
            })?;
            format!("{}: {}", code_span(&error), cell(&section))
        }
        None => String::new(),
    };

    Ok(vec![
        method,
        parameters.join("; "),
        code_span(&success),
        errors,
        cell(&first_paragraph(&documentation)),
    ])
}

/// Returns `name: Type` of `parameter`. When its type, behind a reference
/// or an `Option`, is a request, the public fields of the struct of that
/// name follow, with how many fields are private; a request that is a
/// generic parameter, an enum, or a type the crate does not define once
/// is marked as not expanded.
fn parameter(parameter: &PatType, generics: &Generics, items: &[Located<'_>]) -> String {
    let text = code_span(&format!(
        "{}: {}",
        pattern_text(&parameter.pat),
        type_text(&parameter.ty)
    ));
    let mut inner = parameter.ty.as_ref();
    loop {
        inner = match inner {
            Type::Reference(reference) => &reference.elem,
            _ if type_name(inner).is_some_and(|name| name == "Option") => {
                match type_arguments(inner).first() {
                    Some(wrapped) => wrapped,
                    None => break,
                }
            }
            _ => break,
        };
    }
    let Some(request) = type_name(inner).filter(|name| name.ends_with(REQUEST_SUFFIX)) else {
        return text;
    };
    let generic = generics
        .type_params()
        .any(|parameter| parameter.ident == request);
    let definitions: Vec<&ItemStruct> = items
        .iter()
        .filter_map(|(_, item, _)| match item {
            Item::Struct(definition) if definition.ident == request => Some(definition),
            _ => None,
        })
        .collect();
    let (false, [definition]) = (generic, definitions.as_slice()) else {
        return format!("{text} (fields not expanded)");
    };
    let named = match &definition.fields {
        Fields::Named(named) => named,
        Fields::Unit => return text,
        Fields::Unnamed(_) => return format!("{text} (fields not expanded)"),
    };
    let (public, private): (Vec<_>, Vec<_>) = named
        .named
        .iter()
        .partition(|field| matches!(field.vis, Visibility::Public(_)));
    let mut fields: Vec<String> = public
        .iter()
        .filter_map(|field| field.ident.as_ref().map(|name| (name, &field.ty)))
        .map(|(name, kind)| code_span(&format!("{name}: {}", type_text(kind))))
        .collect();
    if !private.is_empty() {
        fields.push(format!("{} private", private.len()));
    }
    match fields.as_slice() {
        [] => text,
        [only] => format!("{text} with {only}"),
        [listed @ .., last] => format!("{text} with {} and {last}", listed.join(", ")),
    }
}

/// Returns the name of the type a path type ends in.
pub(super) fn type_name(kind: &Type) -> Option<String> {
    match kind {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

/// Returns the type arguments of the last segment of a path type.
fn type_arguments(kind: &Type) -> Vec<&Type> {
    let Type::Path(path) = kind else {
        return Vec::new();
    };
    let Some(PathArguments::AngleBracketed(arguments)) =
        path.path.segments.last().map(|segment| &segment.arguments)
    else {
        return Vec::new();
    };

    arguments
        .args
        .iter()
        .filter_map(|argument| match argument {
            GenericArgument::Type(argument) => Some(argument),
            _ => None,
        })
        .collect()
}

/// Returns what a returned future resolves to: the `Output` of an
/// `impl Future` or `dyn Future`, through `Pin` and `Box`, or the value
/// type of a `BoxFuture`.
fn future_output(kind: &Type) -> Option<&Type> {
    let bounds = match kind {
        Type::ImplTrait(implemented) => &implemented.bounds,
        Type::TraitObject(object) => &object.bounds,
        Type::Paren(inner) => return future_output(&inner.elem),
        _ => {
            let wrapped = type_arguments(kind).into_iter().next();
            return match type_name(kind).as_deref() {
                Some("Pin" | "Box") => wrapped.and_then(future_output),
                Some("BoxFuture" | "LocalBoxFuture") => wrapped,
                _ => None,
            };
        }
    };

    bounds.iter().find_map(|bound| {
        let TypeParamBound::Trait(bound) = bound else {
            return None;
        };
        let segment = bound
            .path
            .segments
            .last()
            .filter(|segment| segment.ident == "Future")?;
        let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
            return None;
        };

        arguments.args.iter().find_map(|argument| match argument {
            GenericArgument::AssocType(output) if output.ident == "Output" => Some(&output.ty),
            _ => None,
        })
    })
}

/// Returns the success type a reader sees for `returned` and, for a
/// `Result`, its error type, looking through a type alias of the crate.
///
/// # Errors
/// Returns an error for a `Result` whose error type cannot be told from
/// its arguments, `io` and `fmt` results, or a type alias of the crate.
fn outcome(returned: &Type, items: &[Located<'_>]) -> Result<(String, Option<String>), String> {
    let name = type_name(returned).unwrap_or_default();
    let arguments = type_arguments(returned);
    let module = match returned {
        Type::Path(path) if path.path.segments.len() > 1 => path
            .path
            .segments
            .iter()
            .rev()
            .nth(1)
            .map(|segment| segment.ident.to_string()),
        _ => None,
    };
    if name == "Result" {
        match (arguments.as_slice(), module.as_deref()) {
            ([success, error], _) => return Ok((type_text(success), Some(type_text(error)))),
            ([success], Some("io")) => {
                return Ok((type_text(success), Some("io::Error".to_string())));
            }
            ([], Some("fmt")) => return Ok(("()".to_string(), Some("fmt::Error".to_string()))),
            _ => {}
        }
    }
    let alias = items.iter().find_map(|(_, item, _)| match item {
        Item::Type(alias) if alias.ident == name => Some(alias),
        _ => None,
    });
    let Some(alias) =
        alias.filter(|alias| type_name(&alias.ty).is_some_and(|target| target == "Result"))
    else {
        if name == "Result" {
            return Err(format!(
                "cannot tell the error type of `{}`",
                type_text(returned)
            ));
        }
        return Ok((type_text(returned), None));
    };
    let [aliased_success, error] = type_arguments(&alias.ty)[..] else {
        return Err(format!("cannot tell the error type of the alias `{name}`"));
    };
    let parameter = alias
        .generics
        .type_params()
        .next()
        .map(|parameter| parameter.ident.to_string());
    let success = match (parameter, arguments.first()) {
        (Some(parameter), Some(argument)) if type_text(aliased_success) == parameter => {
            type_text(argument)
        }
        (None, None) => type_text(aliased_success),
        _ => {
            return Err(format!(
                "cannot tell the success type of the alias `{name}`"
            ));
        }
    };

    Ok((success, Some(type_text(error))))
}

/// Returns whether `attributes` hide the item from documentation.
fn hidden(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("doc")
            && attribute
                .meta
                .require_list()
                .is_ok_and(|list| tokens_text(&list.tokens) == "hidden")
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

#[cfg(test)]
#[path = "source_test.rs"]
mod tests;
