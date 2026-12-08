//! Rust types, generics, and patterns written from their syntax tree as a
//! reader writes them, without the `crate::` prefix, which names no crate
//! on a page.

use quote::ToTokens;
use syn::punctuated::Punctuated;
use syn::token::Plus;
use syn::{
    GenericArgument, GenericParam, Generics, Pat, PathArguments, Receiver, ReturnType, Type,
    TypeParamBound, WherePredicate,
};

/// Writes the type `kind`.
pub(super) fn type_text(kind: &Type) -> String {
    match kind {
        Type::Path(path) if path.qself.is_none() => path_text(&path.path),
        Type::Reference(reference) => format!(
            "&{}{}{}",
            reference
                .lifetime
                .as_ref()
                .map_or_else(String::new, |lifetime| format!("{lifetime} ")),
            if reference.mutability.is_some() {
                "mut "
            } else {
                ""
            },
            type_text(&reference.elem)
        ),
        Type::Slice(slice) => format!("[{}]", type_text(&slice.elem)),
        Type::Array(array) => format!("[{}; {}]", type_text(&array.elem), tokens_text(&array.len)),
        Type::Ptr(pointer) => format!(
            "*{} {}",
            if pointer.mutability.is_some() {
                "mut"
            } else {
                "const"
            },
            type_text(&pointer.elem)
        ),
        Type::Tuple(tuple) if tuple.elems.len() == 1 => {
            format!("({},)", type_text(&tuple.elems[0]))
        }
        Type::Tuple(tuple) => format!("({})", list(tuple.elems.iter().map(type_text))),
        Type::ImplTrait(implemented) => format!("impl {}", bounds_text(&implemented.bounds)),
        Type::TraitObject(object) => format!("dyn {}", bounds_text(&object.bounds)),
        Type::BareFn(function) => format!(
            "{}fn({}){}",
            if function.unsafety.is_some() {
                "unsafe "
            } else {
                ""
            },
            list(function.inputs.iter().map(|input| type_text(&input.ty))),
            return_text(&function.output)
        ),
        Type::Paren(inner) => format!("({})", type_text(&inner.elem)),
        other => tokens_text(other),
    }
}

/// Writes the generic parameters of `generics`, then its `where` clause.
pub(super) fn generics_text(generics: &Generics) -> String {
    let mut text = String::new();
    if !generics.params.is_empty() {
        text = format!(
            "<{}>",
            list(generics.params.iter().map(|parameter| match parameter {
                GenericParam::Lifetime(lifetime) => tokens_text(lifetime),
                GenericParam::Type(parameter) => {
                    let bounds = if parameter.bounds.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", bounds_text(&parameter.bounds))
                    };
                    format!("{}{bounds}", parameter.ident)
                }
                GenericParam::Const(constant) => {
                    format!("const {}: {}", constant.ident, type_text(&constant.ty))
                }
            }))
        );
    }
    if let Some(clause) = &generics.where_clause {
        let predicates = clause.predicates.iter().map(|predicate| match predicate {
            WherePredicate::Type(bounded) => format!(
                "{}: {}",
                type_text(&bounded.bounded_ty),
                bounds_text(&bounded.bounds)
            ),
            other => tokens_text(other),
        });
        text = format!("{text} where {}", list(predicates));
    }

    text
}

/// Writes the receiver of a method: `self`, `&self`, `&mut self`, or
/// `self` with its explicit type.
pub(super) fn receiver_text(receiver: &Receiver) -> String {
    match (&receiver.reference, &receiver.colon_token) {
        (Some((_, lifetime)), _) => format!(
            "&{}{}self",
            lifetime
                .as_ref()
                .map_or_else(String::new, |lifetime| format!("{lifetime} ")),
            if receiver.mutability.is_some() {
                "mut "
            } else {
                ""
            }
        ),
        (None, Some(_)) => format!("self: {}", type_text(&receiver.ty)),
        (None, None) => "self".to_string(),
    }
}

/// Writes the binding of a parameter, without `mut` or `ref`, which do
/// not concern a caller.
pub(super) fn pattern_text(pattern: &Pat) -> String {
    match pattern {
        Pat::Ident(binding) => binding.ident.to_string(),
        other => tokens_text(other),
    }
}

/// Writes `node` from its tokens, for what has no structure a reader needs.
pub(super) fn tokens_text(node: &impl ToTokens) -> String {
    let mut text = node.to_token_stream().to_string();
    for (spaced, written) in [
        (" :: ", "::"),
        (" ,", ","),
        (" : ", ": "),
        ("< ", "<"),
        (" >", ">"),
    ] {
        text = text.replace(spaced, written);
    }

    text
}

/// Writes a path, without a leading `crate` segment.
fn path_text(path: &syn::Path) -> String {
    let segments = path
        .segments
        .iter()
        .enumerate()
        .filter(|(index, segment)| *index > 0 || segment.ident != "crate")
        .map(|(_, segment)| {
            let arguments = match &segment.arguments {
                PathArguments::None => String::new(),
                PathArguments::AngleBracketed(arguments) => format!(
                    "<{}>",
                    list(arguments.args.iter().map(|argument| match argument {
                        GenericArgument::Type(kind) => type_text(kind),
                        GenericArgument::AssocType(associated) => {
                            format!("{} = {}", associated.ident, type_text(&associated.ty))
                        }
                        GenericArgument::Constraint(constraint) => {
                            format!("{}: {}", constraint.ident, bounds_text(&constraint.bounds))
                        }
                        other => tokens_text(other),
                    }))
                ),
                PathArguments::Parenthesized(arguments) => format!(
                    "({}){}",
                    list(arguments.inputs.iter().map(type_text)),
                    return_text(&arguments.output)
                ),
            };
            format!("{}{arguments}", segment.ident)
        });
    let text = segments.collect::<Vec<_>>().join("::");

    match path.leading_colon {
        Some(_) => format!("::{text}"),
        None => text,
    }
}

/// Writes trait and lifetime bounds joined by `+`.
fn bounds_text(bounds: &Punctuated<TypeParamBound, Plus>) -> String {
    bounds
        .iter()
        .map(|bound| match bound {
            TypeParamBound::Trait(bound) => format!(
                "{}{}",
                if matches!(bound.modifier, syn::TraitBoundModifier::Maybe(_)) {
                    "?"
                } else {
                    ""
                },
                path_text(&bound.path)
            ),
            other => tokens_text(other),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Writes ` -> Type` for a declared return type, nothing otherwise.
fn return_text(output: &ReturnType) -> String {
    match output {
        ReturnType::Default => String::new(),
        ReturnType::Type(_, kind) => format!(" -> {}", type_text(kind)),
    }
}

/// Joins written items with `, `.
fn list(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
#[path = "rust_text_test.rs"]
mod tests;
