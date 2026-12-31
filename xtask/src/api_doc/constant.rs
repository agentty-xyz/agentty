//! Integer constants read from Rust source by qualified name, evaluated
//! from the expressions that define them, with every name inside a
//! definition resolved as the compiler would or not at all.

use std::collections::BTreeMap;

use syn::{BinOp, Expr, GenericParam, ImplItem, Item, Lit, Pat, Stmt, TraitItem, Type};

use crate::api_doc::rust_source::{test_only, tokens_text};

/// Deepest chain of constants defined by other constants that is followed.
const MAX_DEPTH: usize = 16;

/// Why a constant compiled only for tests is refused.
const TEST_ONLY: &str = "is compiled only for tests";

/// The integer constants of a set of Rust files, by qualified name:
/// `NAME` at the top level of a file, `Type::NAME` in an inherent `impl`
/// block in the file that defines `Type`, and `Type::default().field` in
/// the struct literal that `impl Default` returns there.
#[derive(Default)]
pub(super) struct Constants {
    /// The files read, in the order they were added.
    files: Vec<String>,
    /// Every definition of each qualified name, readable or not.
    definitions: BTreeMap<String, Vec<Definition>>,
    /// The files that define each type name at their top level.
    types: BTreeMap<String, Vec<String>>,
}

/// One constant: its defining expression, or why it is not read, and the
/// scope its names resolve in.
struct Definition {
    expression: Result<Expr, String>,
    file: String,
    /// Whether it is at the top level of its file, where a bare name of
    /// another definition of that file reaches it.
    top_level: bool,
    /// The type whose constants `Self::` names.
    owner: Option<String>,
    /// Generic parameters and local items that a bare name of the
    /// expression may mean instead of a top-level constant.
    shadowed: Vec<String>,
}

/// Where a name is looked up from, which decides what a missing name means.
enum Lookup<'scope> {
    /// A marker on the page.
    Page,
    /// A bare name inside a definition of the file `file`.
    File(&'scope str),
    /// `Type::NAME` or `Self::NAME` inside a definition.
    Type,
}

impl Constants {
    /// Adds the constants of `file`, read from the source file `name`.
    pub(super) fn add(&mut self, name: &str, file: syn::File) {
        self.files.push(name.to_string());
        let defined: Vec<String> = file
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Struct(definition) => Some(definition.ident.to_string()),
                Item::Enum(definition) => Some(definition.ident.to_string()),
                Item::Union(definition) => Some(definition.ident.to_string()),
                _ => None,
            })
            .collect();
        for type_name in &defined {
            self.types
                .entry(type_name.clone())
                .or_default()
                .push(name.to_string());
        }
        for item in file.items {
            self.add_item(name, item, &defined, None);
        }
    }

    /// Adds the constants of `item` of the file `name`, which defines the
    /// types `defined`; `module` names the inline module it is in.
    fn add_item(&mut self, name: &str, item: Item, defined: &[String], module: Option<&str>) {
        let unread = |reason: &str| -> Result<Expr, String> {
            Err(module.map_or_else(|| reason.to_string(), inline))
        };
        match item {
            Item::Const(constant) => {
                let expression = if module.is_some() {
                    unread("")
                } else if test_only(&constant.attrs) {
                    unread(TEST_ONLY)
                } else {
                    Ok(*constant.expr)
                };
                let top_level = module.is_none();
                let ident = constant.ident.to_string();
                self.insert(&ident, expression, name, top_level, None, Vec::new());
            }
            Item::Static(item) => {
                let reason = unread("is a `static`, not a constant");
                self.insert(
                    &item.ident.to_string(),
                    reason,
                    name,
                    false,
                    None,
                    Vec::new(),
                );
            }
            Item::Mod(inner) => {
                let ident = inner.ident.to_string();
                for item in inner.content.map_or_else(Vec::new, |(_, items)| items) {
                    self.add_item(name, item, defined, Some(module.unwrap_or(&ident)));
                }
            }
            Item::Trait(definition) => {
                for item in definition.items {
                    if let TraitItem::Const(constant) = item {
                        let qualified = format!("{}::{}", definition.ident, constant.ident);
                        let reason = unread("is a trait constant, which is not read");
                        self.insert(&qualified, reason, name, false, None, Vec::new());
                    }
                }
            }
            Item::Impl(block) => self.add_impl(name, block, defined, module),
            _ => {}
        }
    }

    /// Adds the associated constants and `default()` fields of `block`.
    fn add_impl(
        &mut self,
        name: &str,
        block: syn::ItemImpl,
        defined: &[String],
        module: Option<&str>,
    ) {
        let Some(owner) = type_name(&block.self_ty) else {
            return;
        };
        let bare = matches!(
            block.self_ty.as_ref(),
            Type::Path(path) if path.qself.is_none() && path.path.segments.len() == 1
        );
        let default = block
            .trait_
            .as_ref()
            .is_some_and(|(path, _)| path.is_ident("Default"));
        let refusal = if let Some(module) = module {
            Some(inline(module))
        } else if test_only(&block.attrs) {
            Some(TEST_ONLY.to_string())
        } else if !bare {
            Some(format!(
                "is in an `impl {}` block, whose type is named through a path, which is not read",
                tokens_text(&block.self_ty)
            ))
        } else if !defined.contains(&owner) {
            Some(format!(
                "is in an `impl` block outside the file that defines `{owner}`, which is not read"
            ))
        } else if block.trait_.is_some() && !default {
            Some("is a trait constant, which is not read".to_string())
        } else {
            None
        };
        let generics: Vec<String> = block
            .generics
            .params
            .iter()
            .filter_map(|parameter| match parameter {
                GenericParam::Const(parameter) => Some(parameter.ident.to_string()),
                GenericParam::Type(parameter) => Some(parameter.ident.to_string()),
                GenericParam::Lifetime(_) => None,
            })
            .collect();
        for item in block.items {
            match item {
                ImplItem::Const(constant) if !default => {
                    let expression = match &refusal {
                        Some(reason) => Err(reason.clone()),
                        None if test_only(&constant.attrs) => Err(TEST_ONLY.to_string()),
                        None => Ok(constant.expr),
                    };
                    let qualified = format!("{owner}::{}", constant.ident);
                    self.insert(
                        &qualified,
                        expression,
                        name,
                        false,
                        Some(&owner),
                        generics.clone(),
                    );
                }
                ImplItem::Fn(method) if default && method.sig.ident == "default" => {
                    let mut shadowed = generics.clone();
                    shadowed.extend(method.block.stmts.iter().filter_map(local_name));
                    let Some(Stmt::Expr(Expr::Struct(literal), None)) =
                        method.block.stmts.into_iter().last()
                    else {
                        continue;
                    };
                    for field in literal.fields {
                        if let syn::Member::Named(member) = field.member {
                            let qualified = format!("{owner}::default().{member}");
                            let expression = refusal.clone().map_or(Ok(field.expr), Err);
                            self.insert(
                                &qualified,
                                expression,
                                name,
                                false,
                                Some(&owner),
                                shadowed.clone(),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Returns the value of the constant `qualified` a page names.
    ///
    /// # Errors
    /// Returns an error naming the constant when no listed file defines it,
    /// when more than one does, when it cannot be read, when its expression
    /// uses anything but integer literals, other constants, `+`, `-`, `*`,
    /// `<<`, and parentheses, or names a constant the compiler would not
    /// resolve to, or when its value overflows.
    pub(super) fn value(&self, qualified: &str) -> Result<u128, String> {
        if let Some((owner, _)) = qualified.split_once("::") {
            self.unique_type(owner)?;
        }
        let definition = self.lookup(qualified, &Lookup::Page)?;

        self.evaluate_definition(qualified, definition, 0)
    }

    fn insert(
        &mut self,
        qualified: &str,
        expression: Result<Expr, String>,
        file: &str,
        top_level: bool,
        owner: Option<&str>,
        shadowed: Vec<String>,
    ) {
        self.definitions
            .entry(qualified.to_string())
            .or_default()
            .push(Definition {
                expression,
                file: file.to_string(),
                top_level,
                owner: owner.map(ToString::to_string),
                shadowed,
            });
    }

    /// Fails when more than one listed file defines a type named `owner`,
    /// whose constants could then belong to either.
    fn unique_type(&self, owner: &str) -> Result<(), String> {
        match self.types.get(owner).map(Vec::as_slice) {
            Some(files @ [_, _, ..]) => Err(format!(
                "more than one listed file defines a type named `{owner}` ({}), so its constants \
                 cannot be told apart",
                files.join(", ")
            )),
            _ => Ok(()),
        }
    }

    /// Returns the one readable definition of `name` that `lookup` reaches.
    fn lookup(&self, name: &str, lookup: &Lookup<'_>) -> Result<(&Definition, &Expr), String> {
        let candidates: Vec<&Definition> = self
            .definitions
            .get(name)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|definition| match lookup {
                Lookup::File(file) => definition.top_level && definition.file == *file,
                Lookup::Page | Lookup::Type => true,
            })
            .collect();
        let readable: Vec<(&Definition, &Expr)> = candidates
            .iter()
            .filter_map(|definition| {
                definition
                    .expression
                    .as_ref()
                    .ok()
                    .map(|expression| (*definition, expression))
            })
            .collect();
        match (readable.as_slice(), candidates.first()) {
            ([found], _) => Ok(*found),
            ([], Some(unread)) => Err(format!(
                "`{name}` in {} cannot be bound: it {}",
                unread.file,
                unread.expression.as_ref().err().map_or("", String::as_str)
            )),
            ([], None) => Err(match lookup {
                Lookup::Page if self.files.is_empty() => format!(
                    "`{name}` is not found: the page lists no `api_constants` files; list the \
                     file that defines it, or write `<!--=-->` to leave the number unbound"
                ),
                Lookup::Page => format!(
                    "`{name}` is not a constant of {}, the page's `api_constants` files; rename \
                     the marker to the constant's current name, list the file that defines it, or \
                     write `<!--=-->` to leave the number unbound",
                    self.files.join(", ")
                ),
                Lookup::File(file) => format!(
                    "`{name}` is not a top-level constant of {file}; a constant imported with \
                     `use` or defined in another file or module is not followed"
                ),
                Lookup::Type => format!(
                    "`{name}` is not a constant of an `impl` block in the listed file that \
                     defines its type"
                ),
            }),
            (many, _) => {
                let files: Vec<&str> = many
                    .iter()
                    .map(|(definition, _)| definition.file.as_str())
                    .collect();
                Err(format!(
                    "`{name}` is defined more than once: {}",
                    files.join(", ")
                ))
            }
        }
    }

    fn evaluate_definition(
        &self,
        name: &str,
        (definition, expression): (&Definition, &Expr),
        depth: usize,
    ) -> Result<u128, String> {
        if depth > MAX_DEPTH {
            return Err(format!(
                "`{name}` is defined through more than {MAX_DEPTH} constants"
            ));
        }

        self.evaluate(expression, definition, depth + 1)
            .map_err(|error| format!("`{name}` in {}: {error}", definition.file))
    }

    fn evaluate(
        &self,
        expression: &Expr,
        scope: &Definition,
        depth: usize,
    ) -> Result<u128, String> {
        match expression {
            Expr::Lit(literal) => match &literal.lit {
                Lit::Int(integer) => integer
                    .base10_parse::<u128>()
                    .map_err(|error| error.to_string()),
                _ => Err(unsupported(expression)),
            },
            Expr::Paren(inner) => self.evaluate(&inner.expr, scope, depth),
            Expr::Path(path) => self.evaluate_path(path, scope, depth),
            Expr::Binary(binary) => {
                let left = self.evaluate(&binary.left, scope, depth)?;
                let right = self.evaluate(&binary.right, scope, depth)?;
                let value = match binary.op {
                    BinOp::Add(_) => left.checked_add(right),
                    BinOp::Sub(_) => left.checked_sub(right),
                    BinOp::Mul(_) => left.checked_mul(right),
                    BinOp::Shl(_) => u32::try_from(right)
                        .ok()
                        .and_then(|shift| left.checked_shl(shift)),
                    _ => return Err(unsupported(expression)),
                };

                value.ok_or_else(|| format!("`{}` overflows", expression_text(expression)))
            }
            _ => Err(unsupported(expression)),
        }
    }

    /// Evaluates the constant a path inside the definition `scope` names: a
    /// bare name only as a top-level constant of the same file, `Self::NAME`
    /// as one of its own type, and `Type::NAME` as one of a listed type.
    fn evaluate_path(
        &self,
        path: &syn::ExprPath,
        scope: &Definition,
        depth: usize,
    ) -> Result<u128, String> {
        let plain = path.qself.is_none()
            && path.path.leading_colon.is_none()
            && path
                .path
                .segments
                .iter()
                .all(|segment| segment.arguments.is_none());
        let segments: Vec<String> = path
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        match segments.as_slice() {
            [name] if plain => {
                if scope.shadowed.contains(name) {
                    return Err(format!(
                        "`{name}` is a generic parameter or a local item of the definition, which \
                         is not followed"
                    ));
                }
                let definition = self.lookup(name, &Lookup::File(&scope.file))?;
                self.evaluate_definition(name, definition, depth)
            }
            [owner, name] if plain => {
                let owner = if owner == "Self" {
                    scope
                        .owner
                        .as_deref()
                        .ok_or("`Self` is used outside an `impl` block")?
                } else {
                    owner
                };
                self.unique_type(owner)?;
                let qualified = format!("{owner}::{name}");
                let definition = self.lookup(&qualified, &Lookup::Type)?;
                self.evaluate_definition(&qualified, definition, depth)
            }
            _ => Err(format!(
                "`{}` is not followed: a definition may name another constant only as `NAME`, \
                 `Self::NAME`, or `Type::NAME`",
                path_text(&path.path)
            )),
        }
    }
}

/// Says that a constant is in the inline module `module`.
fn inline(module: &str) -> String {
    format!("is in the inline module `{module}`, which is not read")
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

/// Returns `path` with its segments joined by `::`.
fn path_text(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

/// Returns the name a statement of a function body binds: a local item or
/// a `let` binding.
fn local_name(statement: &Stmt) -> Option<String> {
    let pattern = match statement {
        Stmt::Item(Item::Const(item)) => return Some(item.ident.to_string()),
        Stmt::Item(Item::Static(item)) => return Some(item.ident.to_string()),
        Stmt::Local(local) => &local.pat,
        _ => return None,
    };
    let pattern = match pattern {
        Pat::Type(typed) => typed.pat.as_ref(),
        _ => pattern,
    };

    match pattern {
        Pat::Ident(binding) => Some(binding.ident.to_string()),
        _ => None,
    }
}

/// Says that `expression` is outside what a constant may be defined by.
fn unsupported(expression: &Expr) -> String {
    format!(
        "`{}` is not an integer literal, another constant, `+`, `-`, `*`, `<<`, or parentheses",
        expression_text(expression)
    )
}

/// Returns `expression` as a reader writes it: the shapes a constant's
/// definition holds are written from the syntax tree, others from their
/// tokens.
fn expression_text(expression: &Expr) -> String {
    match expression {
        Expr::Binary(binary) => format!(
            "{} {} {}",
            expression_text(&binary.left),
            tokens_text(&binary.op),
            expression_text(&binary.right)
        ),
        Expr::Paren(inner) => format!("({})", expression_text(&inner.expr)),
        Expr::Unary(unary) => format!("{}{}", tokens_text(&unary.op), expression_text(&unary.expr)),
        Expr::Call(call) => format!(
            "{}({})",
            expression_text(&call.func),
            call.args
                .iter()
                .map(expression_text)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Expr::MethodCall(call) => format!(
            "{}.{}({})",
            expression_text(&call.receiver),
            call.method,
            call.args
                .iter()
                .map(expression_text)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Expr::Cast(cast) => format!(
            "{} as {}",
            expression_text(&cast.expr),
            tokens_text(&cast.ty)
        ),
        Expr::Path(path) if path.qself.is_none() => path_text(&path.path),
        _ => tokens_text(expression),
    }
}

#[cfg(test)]
#[path = "constant_test.rs"]
mod tests;
