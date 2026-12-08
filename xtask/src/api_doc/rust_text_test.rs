//! Rust types, generics, receivers, and patterns written from their syntax
//! tree.

use syn::{FnArg, ItemFn, Type};

use super::{generics_text, pattern_text, receiver_text, type_text};

/// Parses `text` as a type and writes it back.
fn written(text: &str) -> String {
    type_text(&syn::parse_str::<Type>(text).expect("the type parses"))
}

#[test]
fn types_are_written_as_a_reader_writes_them() {
    // Arrange
    let types = [
        ("crate::model::Thing", "model::Thing"),
        ("my_crate::Thing", "my_crate::Thing"),
        ("::std::vec::Vec<crate::A>", "::std::vec::Vec<A>"),
        ("& 'a mut [u8]", "&'a mut [u8]"),
        ("&str", "&str"),
        ("[u8; KEY_LENGTH]", "[u8; KEY_LENGTH]"),
        ("*const u8", "*const u8"),
        ("*mut u8", "*mut u8"),
        ("()", "()"),
        ("(u8,)", "(u8,)"),
        ("(u8, String)", "(u8, String)"),
        ("impl Into<String> + Send", "impl Into<String> + Send"),
        (
            "Box<dyn Fn(&str) -> bool + Send + 'static>",
            "Box<dyn Fn(&str) -> bool + Send + 'static>",
        ),
        ("Box<dyn FnMut()>", "Box<dyn FnMut()>"),
        ("fn(u8) -> u8", "fn(u8) -> u8"),
        ("unsafe fn()", "unsafe fn()"),
        (
            "impl Future<Output = Result<u8, E>>",
            "impl Future<Output = Result<u8, E>>",
        ),
        ("impl Iterator<Item: Send>", "impl Iterator<Item: Send>"),
        ("Cow<'a, str>", "Cow<'a, str>"),
        ("Array<u8, 3>", "Array<u8, 3>"),
        ("(dyn Trait)", "(dyn Trait)"),
        ("impl ?Sized + Trait", "impl ?Sized + Trait"),
        ("<T as Trait>::Output", "<T as Trait>::Output"),
        ("!", "!"),
        ("_", "_"),
    ];

    // Act
    let texts: Vec<String> = types.iter().map(|(text, _)| written(text)).collect();

    // Assert
    let expected: Vec<&str> = types.iter().map(|(_, text)| *text).collect();
    assert_eq!(texts, expected);
}

#[test]
fn generics_receivers_and_bindings_are_written_without_trailing_commas() {
    // Arrange
    let function: ItemFn = syn::parse_str(
        "fn f<'a: 'b, 'b, T: Into<String> + ?Sized, U, const N: usize>(&'a mut self, mut count: \
         usize, (a, b): (u8, u8)) where T: Clone, U: Send, 'a: 'b, {}",
    )
    .expect("the function parses");
    let receivers: Vec<ItemFn> = ["fn f(self)", "fn f(&self)", "fn f(self: Box<Self>)"]
        .iter()
        .map(|text| syn::parse_str(&format!("{text} {{}}")).expect("the function parses"))
        .collect();

    // Act
    let generics = generics_text(&function.sig.generics);
    let inputs: Vec<String> = function
        .sig
        .inputs
        .iter()
        .map(|input| match input {
            FnArg::Receiver(receiver) => receiver_text(receiver),
            FnArg::Typed(parameter) => pattern_text(&parameter.pat),
        })
        .chain(
            receivers
                .iter()
                .filter_map(|function| match &function.sig.inputs[0] {
                    FnArg::Receiver(receiver) => Some(receiver_text(receiver)),
                    FnArg::Typed(_) => None,
                }),
        )
        .collect();

    // Assert
    assert_eq!(
        generics,
        "<'a: 'b, 'b, T: Into<String> + ?Sized, U, const N: usize> where T: Clone, U: Send, 'a: 'b"
    );
    assert_eq!(
        inputs,
        [
            "&'a mut self",
            "count",
            "(a, b)",
            "self",
            "&self",
            "self: Box<Self>"
        ]
    );
    assert_eq!(generics_text(&syn::Generics::default()), "");
}
