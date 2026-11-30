//! Constants read from Rust source, the expressions that define them, and
//! how the names inside those expressions resolve.

use super::Constants;

/// Source with every way a constant can be defined.
const SOURCE: &str = r#"
const KIB: usize = 1 << 10;
const BASE: u32 = 4_096u32;

pub struct Limits;
pub struct Pair(u8);
pub enum Unit {}
pub union Raw {
    byte: u8,
}
pub struct Holder<'a, T>(&'a T);

impl<'a, T> Holder<'a, T> {
    const SIZE: usize = T;
}

impl Limits {
    pub const MAX: usize = (2 + 2) * KIB - Self::SPARE;
    const SPARE: usize = 24;
    const CYCLE: usize = Self::CYCLE;
    const CALL: usize = size();
    const SHIFT: u128 = 1 << 200;
    const BIG: u128 = 340_282_366_920_938_463_463_374_607_431_768_211_455 * 2;
    const BELOW: usize = 1 - 2;
    const DIVIDED: usize = 8 / 2;
    const TEXT: &str = "8";
    const HUGE: u128 = 999_999_999_999_999_999_999_999_999_999_999_999_999;
    const PATH: usize = crate::server::MAX;
    const TYPED: usize = Pair::WIDTH;
    const NEGATIVE: usize = -1;
    const ARGS: usize = size(1, 2);
    const LEN: usize = TEXT.len();
    const CAST: usize = 1 as usize;
    const GROUPED: u128 = (1 << 127) * 2;
    #[cfg(test)]
    const TESTED: usize = 1;
    fn helper() {}
}

impl Trait for Limits {
    const IGNORED: usize = 1;
}

impl Default for Limits {
    fn default() -> Self {
        let _unused = Self { bytes: 1, calls: 1 };
        Self {
            bytes: 65_536,
            calls: BASE,
        }
    }
}

impl Default for Pair {
    fn default() -> Self {
        Self { 0: 1 }
    }
}

impl Default for Unit {
    fn default() -> Self {
        Unit
    }
}

impl [u8] {
    const SLICE: usize = 1;
}

#[cfg(test)]
const SPLIT: usize = 1;
#[cfg(not(test))]
const SPLIT: usize = 2;

const DOUBLED: usize = Limits::MAX * 2;

fn unrelated() {}
"#;

/// Returns the constants of [`SOURCE`], read as `limits.rs`.
fn constants() -> Constants {
    let mut constants = Constants::default();
    constants.add(
        "limits.rs",
        syn::parse_file(SOURCE).expect("fixture source parses"),
    );

    constants
}

/// Returns the constants of `files`, each a `(name, source)` pair.
fn read(files: &[(&str, &str)]) -> Constants {
    let mut constants = Constants::default();
    for (name, source) in files {
        constants.add(name, syn::parse_file(source).expect("source parses"));
    }

    constants
}

#[test]
fn constants_evaluate_literals_other_constants_and_arithmetic() {
    // Arrange
    let constants = constants();

    // Act
    let values = [
        "KIB",
        "BASE",
        "Limits::MAX",
        "Limits::default().bytes",
        "Limits::default().calls",
        "SPLIT",
        "DOUBLED",
    ]
    .map(|name| constants.value(name));

    // Assert
    assert_eq!(
        values,
        [
            Ok(1024),
            Ok(4096),
            Ok(4072),
            Ok(65_536),
            Ok(4096),
            Ok(2),
            Ok(8144)
        ]
    );
}

#[test]
fn constants_refuse_what_cannot_be_evaluated() {
    // Arrange
    let constants = constants();

    // Act
    let errors = [
        "Limits::CALL",
        "Limits::SHIFT",
        "Limits::BIG",
        "Limits::BELOW",
        "Limits::DIVIDED",
        "Limits::TEXT",
        "Limits::HUGE",
        "Limits::PATH",
        "Limits::TYPED",
        "Limits::NEGATIVE",
        "Limits::ARGS",
        "Limits::LEN",
        "Limits::CAST",
        "Holder::SIZE",
        "Limits::GROUPED",
    ]
    .map(|name| constants.value(name).expect_err("the constant is refused"));
    let cycle = constants
        .value("Limits::CYCLE")
        .expect_err("the cycle is refused");

    // Assert
    let unsupported = |name: &str, expression: &str| {
        format!(
            "`Limits::{name}` in limits.rs: `{expression}` is not an integer literal, another \
             constant, `+`, `-`, `*`, `<<`, or parentheses"
        )
    };
    assert_eq!(
        errors,
        [
            unsupported("CALL", "size()"),
            "`Limits::SHIFT` in limits.rs: `1 << 200` overflows".to_string(),
            "`Limits::BIG` in limits.rs: `340_282_366_920_938_463_463_374_607_431_768_211_455 * \
             2` overflows"
                .to_string(),
            "`Limits::BELOW` in limits.rs: `1 - 2` overflows".to_string(),
            unsupported("DIVIDED", "8 / 2"),
            unsupported("TEXT", "\"8\""),
            "`Limits::HUGE` in limits.rs: number too large to fit in target type".to_string(),
            "`Limits::PATH` in limits.rs: `crate::server::MAX` is not followed: a definition may \
             name another constant only as `NAME`, `Self::NAME`, or `Type::NAME`"
                .to_string(),
            "`Limits::TYPED` in limits.rs: `Pair::WIDTH` is not a constant of an `impl` block in \
             the listed file that defines its type"
                .to_string(),
            unsupported("NEGATIVE", "-1"),
            unsupported("ARGS", "size(1, 2)"),
            unsupported("LEN", "TEXT.len()"),
            unsupported("CAST", "1 as usize"),
            "`Holder::SIZE` in limits.rs: `T` is a generic parameter or a local item of the \
             definition, which is not followed"
                .to_string(),
            "`Limits::GROUPED` in limits.rs: `(1 << 127) * 2` overflows".to_string(),
        ]
    );
    assert!(
        cycle.ends_with("`Limits::CYCLE` is defined through more than 16 constants"),
        "{cycle}"
    );
}

#[test]
fn a_constant_that_is_gone_differs_from_one_that_cannot_be_read() {
    // Arrange
    let constants =
        read(&[
            (
                "limits.rs",
                "pub struct Limits;\nimpl Limits {\n    #[cfg(test)]\n    const TESTED: usize = \
                 1;\n}\nimpl Trait for Limits {\n    const IGNORED: usize = 1;\n}\nstatic STORED: \
                 usize = 1;\nmod inner {\n    const NESTED: usize = 1;\n    static FAR: usize = \
                 1;\n    impl Limits {\n        const DEEP: usize = 1;\n    }\n}\npub trait Bound \
                 {\n const LIMIT: usize = 1;\n    fn bound();\n}\nimpl other::Config {\n    const \
                 PATHED: usize = 1;\n}\nimpl Foreign {\n    const ELSEWHERE: usize = \
                 1;\n}\n#[cfg(test)]\nimpl Limits {\n    const IN_TESTS: usize = 1;\n}",
            ),
            ("other.rs", "const KIB: usize = 1;"),
        ]);
    let unlisted = Constants::default();

    // Act
    let errors = [
        "Limits::GONE",
        "Limits::TESTED",
        "Limits::IGNORED",
        "STORED",
        "NESTED",
        "FAR",
        "Limits::DEEP",
        "Bound::LIMIT",
        "Config::PATHED",
        "Foreign::ELSEWHERE",
        "Limits::IN_TESTS",
    ]
    .map(|name| constants.value(name).expect_err("the constant is refused"));
    let nothing_listed = unlisted.value("MAX");

    // Assert
    let unread =
        |name: &str, reason: &str| format!("`{name}` in limits.rs cannot be bound: it {reason}");
    assert_eq!(
        errors,
        [
            "`Limits::GONE` is not a constant of limits.rs, other.rs, the page's `api_constants` \
             files; rename the marker to the constant's current name, list the file that defines \
             it, or write `<!--=-->` to leave the number unbound"
                .to_string(),
            unread("Limits::TESTED", "is compiled only for tests"),
            unread("Limits::IGNORED", "is a trait constant, which is not read"),
            unread("STORED", "is a `static`, not a constant"),
            unread(
                "NESTED",
                "is in the inline module `inner`, which is not read"
            ),
            unread("FAR", "is in the inline module `inner`, which is not read"),
            unread(
                "Limits::DEEP",
                "is in the inline module `inner`, which is not read"
            ),
            unread("Bound::LIMIT", "is a trait constant, which is not read"),
            unread(
                "Config::PATHED",
                "is in an `impl other::Config` block, whose type is named through a path, which \
                 is not read"
            ),
            unread(
                "Foreign::ELSEWHERE",
                "is in an `impl` block outside the file that defines `Foreign`, which is not read"
            ),
            unread("Limits::IN_TESTS", "is compiled only for tests"),
        ]
    );
    assert_eq!(
        nothing_listed,
        Err(
            "`MAX` is not found: the page lists no `api_constants` files; list the file that \
             defines it, or write `<!--=-->` to leave the number unbound"
                .to_string()
        )
    );
}

#[test]
fn a_name_resolves_only_to_the_constant_the_compiler_would_use() {
    // Arrange
    let constants =
        read(
            &[
                (
                    "limits.rs",
                    "use crate::other::OTHER_LIMIT;\npub const FROM_OTHER_FILE: usize = \
                     OTHER_LIMIT * 2;\nconst N: usize = 4;\nconst BYTES: usize = 99;\npub struct \
                     Buf<const N: usize>;\nimpl<const N: usize> Buf<N> {\n    pub const CAP: \
                     usize = N * 2;\n}\npub struct Sized;\nimpl Default for Sized {\n    fn \
                     default() -> Self {\n        const BYTES: usize = 1;\n        let count = \
                     2;\n        static LOCAL: usize = 1;\n        let typed: usize = 3;\n        \
                     let (left, right) = (1, 2);\n        Self { bytes: BYTES, count, typed }\n    \
                     }\n}\npub const KIB: usize = 1024;\npub const TWICE: usize = KIB * 2;\npub \
                     const LOOSE: usize = Self::KIB;",
                ),
                (
                    "unrelated.rs",
                    "const OTHER_LIMIT: usize = 5;\nconst KIB: usize = 1000;\npub struct \
                     Config;\nimpl Config {\n    pub const MAX: usize = 7;\n}",
                ),
                (
                    "config.rs",
                    "pub struct Config;\nimpl Config {\n    pub const DOUBLE: usize = Self::MAX * \
                     2;\n}",
                ),
            ],
        );

    // Act
    let results = [
        "FROM_OTHER_FILE",
        "Buf::CAP",
        "Sized::default().bytes",
        "Sized::default().count",
        "Sized::default().typed",
        "Config::DOUBLE",
        "TWICE",
        "LOOSE",
        "KIB",
    ]
    .map(|name| constants.value(name));

    // Assert
    assert_eq!(
        results,
        [
            Err(
                "`FROM_OTHER_FILE` in limits.rs: `OTHER_LIMIT` is not a top-level constant of \
                 limits.rs; a constant imported with `use` or defined in another file or module \
                 is not followed"
                    .to_string()
            ),
            Err(
                "`Buf::CAP` in limits.rs: `N` is a generic parameter or a local item of the \
                 definition, which is not followed"
                    .to_string()
            ),
            Err(
                "`Sized::default().bytes` in limits.rs: `BYTES` is a generic parameter or a local \
                 item of the definition, which is not followed"
                    .to_string()
            ),
            Err(
                "`Sized::default().count` in limits.rs: `count` is a generic parameter or a local \
                 item of the definition, which is not followed"
                    .to_string()
            ),
            Err(
                "`Sized::default().typed` in limits.rs: `typed` is a generic parameter or a local \
                 item of the definition, which is not followed"
                    .to_string()
            ),
            Err(
                "more than one listed file defines a type named `Config` (unrelated.rs, \
                 config.rs), so its constants cannot be told apart"
                    .to_string()
            ),
            Ok(2048),
            Err("`LOOSE` in limits.rs: `Self` is used outside an `impl` block".to_string()),
            Err("`KIB` is defined more than once: limits.rs, unrelated.rs".to_string()),
        ]
    );
}
