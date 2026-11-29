//! Python declarations rendered from the protocol JSON Schema, committed as
//! the `ag_harness.protocol` module of the Python client.
//!
//! The renderer reads only the schema, so the declarations cannot say
//! anything the schema does not. Objects become `TypedDict` classes,
//! unions and everything else `type` aliases. Python has no anonymous
//! typed dictionaries, so an object inside a union or a property becomes a
//! class named after its definition and its tag, and an object that adds
//! fields to a referenced one, or to each variant of a union it includes,
//! becomes one class per variant holding every field. The renderer
//! understands exactly the keywords the schema uses and fails on any
//! other, so a construct it cannot render faithfully stops the drift check
//! instead of producing a loose type.

use std::fmt::Write as _;

use serde_json::{Map, Value};

/// Keywords the renderer reads.
const RENDERED_KEYWORDS: [&str; 10] = [
    "$ref",
    "additionalProperties",
    "allOf",
    "anyOf",
    "const",
    "items",
    "oneOf",
    "properties",
    "required",
    "type",
];
/// Keywords that only annotate or constrain a value Python types cannot
/// narrow, such as an integer's width; `additionalProperties: false` only
/// closes an object, which `TypedDict` cannot state before Python 3.15.
const IGNORED_KEYWORDS: [&str; 4] = ["default", "description", "format", "minimum"];
/// Python keywords, which cannot name a class field.
const PYTHON_KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// Renders the module of Python declarations for `schema`: a header naming
/// `source` and `regenerate`, the schema's description as the module
/// docstring, and the declarations of each definition, in definition
/// order. Field annotations and `type` aliases are evaluated lazily, so
/// declarations may refer to later ones.
///
/// # Errors
/// Returns the path and keyword of the first schema construct it cannot
/// render.
pub(super) fn render_module(
    schema: &Value,
    source: &str,
    regenerate: &str,
) -> Result<String, String> {
    let definitions = schema
        .get("$defs")
        .and_then(Value::as_object)
        .ok_or("the schema has no `$defs`")?;
    let renderer = Renderer { definitions };
    let mut lines = vec![
        format!("# Generated from `{source}`; do not edit. Regenerate with:"),
        format!("#   {regenerate}"),
    ];
    lines.extend(docstring(schema, ""));
    lines.extend([
        String::new(),
        "from __future__ import annotations".to_string(),
        String::new(),
        "from typing import Any, Literal, NotRequired, TypedDict".to_string(),
    ]);
    let mut declared = Vec::new();
    for (name, definition) in definitions {
        let declarations = renderer
            .definition(name, definition)
            .map_err(|error| format!("`$defs/{name}`{error}"))?;
        for declaration in declarations {
            if declared.contains(&declaration.name) {
                return Err(format!("`{}` is declared twice", declaration.name));
            }
            declared.push(declaration.name);
            lines.extend([String::new(), String::new()]);
            lines.extend(declaration.lines);
        }
    }
    lines.push(String::new());

    Ok(lines.join("\n"))
}

/// One top-level class or `type` alias.
struct Declaration {
    lines: Vec<String>,
    name: String,
}

/// One field of a `TypedDict` class.
#[derive(Clone)]
struct Field {
    name: String,
    required: bool,
    schema: Value,
}

/// One object a schema describes: its fields and the suffix naming it
/// among its definition's variants.
struct Shape {
    description: Option<Value>,
    fields: Vec<Field>,
    suffix: String,
}

impl Shape {
    /// Returns this shape with `other`'s fields added after its own, one
    /// field of a name replacing the earlier, and the suffixes joined.
    fn merged(&self, other: &Self) -> Self {
        let mut fields: Vec<Field> = self
            .fields
            .iter()
            .filter(|field| !other.fields.iter().any(|added| added.name == field.name))
            .cloned()
            .collect();
        fields.extend(other.fields.iter().cloned());

        Self {
            description: other
                .description
                .clone()
                .or_else(|| self.description.clone()),
            fields,
            suffix: format!("{}{}", self.suffix, other.suffix),
        }
    }
}

/// Renders definitions, resolving references against `definitions`.
struct Renderer<'schema> {
    definitions: &'schema Map<String, Value>,
}

impl Renderer<'_> {
    /// Renders definition `name`: one class per object shape, a `type`
    /// alias of their union when there are several, or a `type` alias of
    /// any other type.
    fn definition(&self, name: &str, definition: &Value) -> Result<Vec<Declaration>, String> {
        let object = schema_object(definition)?;
        check_keywords(object)?;
        let is_union = object.contains_key("oneOf") || object.contains_key("anyOf");
        if is_union && !is_object_like(object) {
            return self.union_alias(name, definition);
        }
        if !is_object_like(object) {
            let mut declarations = Vec::new();
            let rendered = self.type_expression(definition, name, &mut declarations)?;
            let mut lines = comment(definition, "");
            lines.push(format!("type {name} = {rendered}"));
            declarations.push(Declaration {
                lines,
                name: name.to_string(),
            });

            return Ok(declarations);
        }
        let shapes = self.shapes(definition)?;
        if let [shape] = shapes.as_slice() {
            let mut declarations = Vec::new();
            let class = self.class(name, shape, &mut declarations)?;
            declarations.push(class);

            return Ok(declarations);
        }
        let mut declarations = Vec::new();
        let mut variants = Vec::new();
        for shape in &shapes {
            let class_name = format!("{name}{}", shape.suffix);
            let class = self.class(&class_name, shape, &mut declarations)?;
            declarations.push(class);
            variants.push((class_name, None));
        }
        declarations.push(union_declaration(name, definition, &variants));

        Ok(declarations)
    }

    /// Renders a union definition as a `type` alias, one variant per line:
    /// a referenced definition by name, an object as a class named after
    /// the definition and its tag, and any other type inline.
    fn union_alias(&self, name: &str, definition: &Value) -> Result<Vec<Declaration>, String> {
        let mut declarations = Vec::new();
        let mut variants = Vec::new();
        for (index, arm) in union_arms(definition)?.iter().enumerate() {
            let rendered = self
                .union_arm(name, index, arm, &mut declarations)
                .map_err(|error| format!("/oneOf/{index}{error}"))?;
            variants.push((rendered, arm.get("description").cloned()));
        }
        declarations.push(union_declaration(name, definition, &variants));

        Ok(declarations)
    }

    /// Renders variant `index` of the union `name`.
    fn union_arm(
        &self,
        name: &str,
        index: usize,
        arm: &Value,
        declarations: &mut Vec<Declaration>,
    ) -> Result<String, String> {
        let object = schema_object(arm)?;
        check_keywords(object)?;
        if !is_object_like(object) {
            return self.type_expression(arm, name, declarations);
        }
        let shapes = self.shapes(arm)?;
        let [shape] = shapes.as_slice() else {
            return Err(": a union variant with several shapes is not supported".to_string());
        };
        let class_name = format!("{name}{}{}", variant_suffix(arm, index), shape.suffix);
        let class = self.class(&class_name, shape, declarations)?;
        declarations.push(class);

        Ok(class_name)
    }

    /// Returns the object shapes `schema` describes: its own fields, after
    /// those of a referenced object, combined with every variant of each
    /// union it holds or includes through `allOf`.
    fn shapes(&self, schema: &Value) -> Result<Vec<Shape>, String> {
        let object = schema_object(schema)?;
        check_keywords(object)?;
        let own = Shape {
            description: object.get("description").cloned(),
            fields: fields(object)?,
            suffix: String::new(),
        };
        let mut shapes = vec![own];
        if let Some(reference) = object.get("$ref") {
            let referenced = self.resolve(reference)?;
            let [base] = self
                .shapes(referenced)?
                .try_into()
                .map_err(|_: Vec<Shape>| {
                    ": a reference beside fields must name a single object".to_string()
                })?;
            shapes = shapes.iter().map(|shape| base.merged(shape)).collect();
            for shape in &mut shapes {
                shape.suffix = String::new();
            }
        }
        if object.contains_key("oneOf") || object.contains_key("anyOf") {
            let variants = self.variant_shapes(schema)?;
            shapes = combine(&shapes, &variants);
        }
        if let Some(included) = object.get("allOf") {
            let included = included.as_array().ok_or("/allOf is not an array")?;
            for (index, part) in included.iter().enumerate() {
                let part = match part.get("$ref") {
                    Some(reference) if part.as_object().is_some_and(|part| part.len() == 1) => {
                        self.resolve(reference)?
                    }
                    _ => part,
                };
                let variants = if is_union(part) && !has_fields(part) {
                    self.variant_shapes(part)
                } else {
                    self.shapes(part)
                }
                .map_err(|error| format!("/allOf/{index}{error}"))?;
                shapes = combine(&shapes, &variants);
            }
        }

        Ok(shapes)
    }

    /// Returns one shape per variant of the union `schema` holds, each
    /// suffixed with its tag.
    fn variant_shapes(&self, schema: &Value) -> Result<Vec<Shape>, String> {
        let mut shapes = Vec::new();
        for (index, arm) in union_arms(schema)?.iter().enumerate() {
            let suffix = variant_suffix(arm, index);
            let arm_shapes = self
                .shapes(arm)
                .map_err(|error| format!("/oneOf/{index}{error}"))?;
            shapes.extend(arm_shapes.into_iter().map(|mut shape| {
                shape.suffix = format!("{suffix}{}", shape.suffix);
                shape
            }));
        }

        Ok(shapes)
    }

    /// Returns the definition a local `$ref` points at.
    fn resolve(&self, reference: &Value) -> Result<&Value, String> {
        let name = reference_name(reference)?;

        self.definitions
            .get(&name)
            .ok_or_else(|| format!(": `$ref` names the unknown definition `{name}`"))
    }

    /// Renders `shape` as the `TypedDict` class `name`, adding the classes
    /// of objects nested in its fields to `declarations`.
    fn class(
        &self,
        name: &str,
        shape: &Shape,
        declarations: &mut Vec<Declaration>,
    ) -> Result<Declaration, String> {
        let mut lines = vec![format!("class {name}(TypedDict):")];
        let description = shape.description.as_ref().map(|description| {
            Value::Object(Map::from_iter([(
                "description".to_string(),
                description.clone(),
            )]))
        });
        if let Some(description) = &description {
            lines.extend(docstring(description, "    "));
        }
        // A blank line separates each docstring from what follows it.
        let mut after_docstring = description.is_some();
        for field in &shape.fields {
            if !is_identifier(&field.name) {
                return Err(format!(
                    ": the field `{}` is not a Python identifier",
                    field.name
                ));
            }
            let hint = format!("{name}{}", pascal_case(&field.name));
            let rendered = self
                .type_expression(&field.schema, &hint, declarations)
                .map_err(|error| format!("/properties/{}{error}", field.name))?;
            let annotation = if field.required {
                rendered
            } else {
                format!("NotRequired[{rendered}]")
            };
            if after_docstring {
                lines.push(String::new());
            }
            lines.push(format!("    {}: {annotation}", field.name));
            let field_docstring = docstring(&field.schema, "    ");
            after_docstring = !field_docstring.is_empty();
            lines.extend(field_docstring);
        }
        if description.is_none() && shape.fields.is_empty() {
            lines.push("    pass".to_string());
        }

        Ok(Declaration {
            lines,
            name: name.to_string(),
        })
    }

    /// Renders `schema` as a Python type, naming the classes of nested
    /// objects after `hint` and adding them to `declarations`.
    fn type_expression(
        &self,
        schema: &Value,
        hint: &str,
        declarations: &mut Vec<Declaration>,
    ) -> Result<String, String> {
        if schema == &Value::Bool(true) {
            return Ok("Any".to_string());
        }
        let object = schema_object(schema)?;
        check_keywords(object)?;
        if is_union(schema) && !is_object_like(object) {
            let mut rendered = Vec::new();
            for (index, arm) in union_arms(schema)?.iter().enumerate() {
                let arm = self
                    .union_arm(hint, index, arm, declarations)
                    .map_err(|error| format!("/oneOf/{index}{error}"))?;
                rendered.push(arm);
            }

            return Ok(join_literals(&rendered).join(" | "));
        }
        if let Some(constant) = object.get("const") {
            return constant
                .as_str()
                .map(|constant| format!("Literal[{}]", string_literal(constant)))
                .ok_or_else(|| ": only string `const` values are supported".to_string());
        }
        if is_object_like(object) {
            let shapes = self.shapes(schema)?;
            let [shape] = shapes.as_slice() else {
                return Err(": a nested object with several shapes is not supported".to_string());
            };
            if shape.fields.is_empty() {
                return Ok(match object.get("additionalProperties") {
                    Some(additional @ Value::Object(_)) => format!(
                        "dict[str, {}]",
                        self.type_expression(additional, hint, declarations)?
                    ),
                    _ => "dict[str, Any]".to_string(),
                });
            }
            let class = self.class(hint, shape, declarations)?;
            declarations.push(class);

            return Ok(hint.to_string());
        }
        if let Some(reference) = object.get("$ref") {
            return reference_name(reference);
        }
        let names = match object.get("type") {
            Some(Value::String(name)) => vec![name.as_str()],
            Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
            None => return Ok("Any".to_string()),
            Some(_) => return Err(": `type` is neither a string nor an array".to_string()),
        };
        let rendered = names
            .into_iter()
            .map(|name| match name {
                "array" => {
                    let items = object.get("items").ok_or("/items is missing")?;
                    let item = self
                        .type_expression(items, hint, declarations)
                        .map_err(|error| format!("/items{error}"))?;

                    Ok(format!("list[{item}]"))
                }
                "boolean" => Ok("bool".to_string()),
                "integer" => Ok("int".to_string()),
                "null" => Ok("None".to_string()),
                "number" => Ok("float".to_string()),
                "string" => Ok("str".to_string()),
                other => Err(format!(": unsupported type `{other}`")),
            })
            .collect::<Result<Vec<_>, String>>()?;

        Ok(rendered.join(" | "))
    }
}

/// Returns `schema` as an object, the only schema form the protocol uses
/// besides `true`.
fn schema_object(schema: &Value) -> Result<&Map<String, Value>, String> {
    schema
        .as_object()
        .ok_or_else(|| ": boolean schemas other than `true` are not supported".to_string())
}

/// Fails on a keyword the renderer neither reads nor may ignore.
fn check_keywords(object: &Map<String, Value>) -> Result<(), String> {
    match object.keys().find(|keyword| {
        !RENDERED_KEYWORDS.contains(&keyword.as_str())
            && !IGNORED_KEYWORDS.contains(&keyword.as_str())
    }) {
        Some(keyword) => Err(format!(": unsupported keyword `{keyword}`")),
        None => Ok(()),
    }
}

/// Returns whether `schema` is a `oneOf` or `anyOf` union.
fn is_union(schema: &Value) -> bool {
    schema.get("oneOf").is_some() || schema.get("anyOf").is_some()
}

/// Returns whether `schema` declares fields of its own.
fn has_fields(schema: &Value) -> bool {
    schema.get("properties").is_some()
}

/// Returns whether `object` describes an object: it has fields, an object
/// `type`, or includes other schemas through `allOf`.
fn is_object_like(object: &Map<String, Value>) -> bool {
    object.contains_key("properties")
        || object.contains_key("allOf")
        || object.get("type").and_then(Value::as_str) == Some("object")
}

/// Returns the variants of the union `schema`.
fn union_arms(schema: &Value) -> Result<&Vec<Value>, String> {
    schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
        .ok_or_else(|| ": a union is not an array".to_string())
}

/// Returns the fields `object` declares, a field outside `required`
/// marked optional.
fn fields(object: &Map<String, Value>) -> Result<Vec<Field>, String> {
    let Some(properties) = object.get("properties") else {
        return Ok(Vec::new());
    };
    let properties = properties
        .as_object()
        .ok_or("/properties is not an object")?;
    let required: Vec<&str> = object
        .get("required")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |required| {
            required.iter().filter_map(Value::as_str).collect()
        });

    Ok(properties
        .iter()
        .map(|(name, schema)| Field {
            name: name.clone(),
            required: required.contains(&name.as_str()),
            schema: schema.clone(),
        })
        .collect())
}

/// Returns every combination of a shape of `shapes` with one of
/// `variants`.
fn combine(shapes: &[Shape], variants: &[Shape]) -> Vec<Shape> {
    shapes
        .iter()
        .flat_map(|shape| variants.iter().map(|variant| shape.merged(variant)))
        .collect()
}

/// Returns the suffix naming the union variant `arm`: its tag, the value
/// of its first string `const` field, or else its only required field, in
/// `PascalCase`; `Variant` and its position otherwise.
fn variant_suffix(arm: &Value, index: usize) -> String {
    let properties = arm.get("properties").and_then(Value::as_object);
    let tag = properties.and_then(|properties| {
        properties
            .values()
            .find_map(|property| property.get("const").and_then(Value::as_str))
    });
    if let Some(tag) = tag {
        return pascal_case(tag);
    }
    let required = arm.get("required").and_then(Value::as_array);
    if let Some([Value::String(only)]) = required.map(Vec::as_slice) {
        return pascal_case(only);
    }

    format!("Variant{index}")
}

/// Returns the definition name a local `$ref` points at.
fn reference_name(reference: &Value) -> Result<String, String> {
    reference
        .as_str()
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
        .map(str::to_string)
        .ok_or_else(|| ": only `#/$defs/` references are supported".to_string())
}

/// Declares `name` as the `type` alias of `variants`, one per line after
/// a comment holding its description, if any.
fn union_declaration(
    name: &str,
    definition: &Value,
    variants: &[(String, Option<Value>)],
) -> Declaration {
    let mut lines = comment(definition, "");
    lines.push(format!("type {name} = ("));
    for (index, (variant, description)) in variants.iter().enumerate() {
        if let Some(description) = description {
            let described = Value::Object(Map::from_iter([(
                "description".to_string(),
                description.clone(),
            )]));
            lines.extend(comment(&described, "    "));
        }
        let separator = if index == 0 { "" } else { "| " };
        lines.push(format!("    {separator}{variant}"));
    }
    lines.push(")".to_string());

    Declaration {
        lines,
        name: name.to_string(),
    }
}

/// Joins the adjacent `Literal[...]` types of `rendered` into one.
fn join_literals(rendered: &[String]) -> Vec<String> {
    let mut joined: Vec<String> = Vec::new();
    for item in rendered {
        let literal = item
            .strip_prefix("Literal[")
            .and_then(|item| item.strip_suffix(']'));
        let previous = joined
            .last_mut()
            .filter(|previous| previous.starts_with("Literal["));
        match (literal, previous) {
            (Some(literal), Some(previous)) => {
                previous.pop();
                let _ = write!(previous, ", {literal}]");
            }
            _ => joined.push(item.clone()),
        }
    }

    joined
}

/// Returns whether `name` can name a class field.
fn is_identifier(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        && !PYTHON_KEYWORDS.contains(&name)
}

/// Returns `text` in `PascalCase`, its words split at every character that
/// is not an ASCII letter or digit.
fn pascal_case(text: &str) -> String {
    text.split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut characters = word.chars();
            characters.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + characters.as_str()
            })
        })
        .collect()
}

/// Returns `text` as a double-quoted Python string literal.
fn string_literal(text: &str) -> String {
    Value::String(text.to_string()).to_string()
}

/// Returns the `description` of `schema` as a docstring at `indent`: one
/// line when it fits on one, none without a description.
fn docstring(schema: &Value, indent: &str) -> Vec<String> {
    let Some(text) = schema.get("description").and_then(Value::as_str) else {
        return Vec::new();
    };
    let mut text = text.replace('\\', "\\\\").replace("\"\"\"", "\\\"\\\"\\\"");
    if text.ends_with('"') {
        text.insert(text.len() - 1, '\\');
    }
    let lines: Vec<&str> = text.lines().collect();
    if let [line] = lines.as_slice() {
        return vec![format!("{indent}\"\"\"{line}\"\"\"")];
    }
    let mut docstring: Vec<String> = lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| match (index, line.is_empty()) {
            (0, _) => format!("{indent}\"\"\"{line}"),
            (_, true) => String::new(),
            (_, false) => format!("{indent}{line}"),
        })
        .collect();
    docstring.push(format!("{indent}\"\"\""));

    docstring
}

/// Returns the `description` of `schema` as comment lines at `indent`.
fn comment(schema: &Value, indent: &str) -> Vec<String> {
    let Some(text) = schema.get("description").and_then(Value::as_str) else {
        return Vec::new();
    };

    text.lines()
        .map(|line| {
            if line.is_empty() {
                format!("{indent}#")
            } else {
                format!("{indent}# {line}")
            }
        })
        .collect()
}
