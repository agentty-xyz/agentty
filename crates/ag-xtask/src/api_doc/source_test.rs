//! Method tables from Rust source: collecting a type's methods across a
//! crate, and what each takes and returns.

use super::render;
use crate::api_doc::block::Block;
use crate::api_doc::module_tree::ModuleFile;

/// Returns a `methods` block for `target`, named through
/// `crates/a/src/lib.rs`.
fn block(target: &str) -> Block {
    Block {
        body: 0..0,
        line: 1,
        omit: Vec::new(),
        renderer: "methods".to_string(),
        source: "crates/a/src/lib.rs".to_string(),
        target: Some(target.to_string()),
    }
}

/// Parses each `(name, source)` of `files` as one file of a module tree.
fn parsed(files: &[(&str, &str)]) -> Vec<ModuleFile> {
    files
        .iter()
        .map(|(name, source)| ModuleFile {
            name: (*name).to_string(),
            file: syn::parse_file(source).expect("fixture source parses"),
        })
        .collect()
}

/// Renders the table of `target` from one `crates/a/src/lib.rs` holding
/// `source`.
fn render_one(target: &str, source: &str) -> Result<String, String> {
    render(&block(target), &parsed(&[("crates/a/src/lib.rs", source)]))
}

/// Returns the trimmed cells of the table row `line`.
fn cells(line: &str) -> Vec<String> {
    line.trim_matches('|')
        .split(" | ")
        .map(|cell| cell.trim().to_string())
        .collect()
}

/// Returns the cells of the row of `method` in `table`.
fn row(table: &str, method: &str) -> Vec<String> {
    cells(
        table
            .lines()
            .find(|line| {
                line.strip_prefix(&format!("| `{method}"))
                    .is_some_and(|rest| rest.starts_with(['`', '<']))
            })
            .expect("the method is a row"),
    )
}

/// A type whose methods are spread over two files and an inline module.
const SPREAD: [(&str, &str); 2] = [
    (
        "crates/a/src/lib.rs",
        r"
/// A service.
pub struct Service;

#[cfg(test)]
pub struct Service;

impl Service {
    /// Opens it.
    pub fn open(&self, id: u8) {}

    pub(crate) fn internal(&self) {}

    #[cfg(test)]
    pub fn tested(&self) {}

    const LIMIT: u8 = 1;
}

impl Display for Service {
    pub fn fmt(&self) {}
}

mod nested {
    impl super::Service {
        /// Nested.
        pub fn nested(&self) {}
    }
}

mod declared;

#[cfg(test)]
mod tests {
    impl super::Service {
        pub fn in_tests(&self) {}
    }
}

#[cfg(all(test, unix))]
impl Service {
    pub fn test_block(&self) {}
}

fn helper() {
    #[cfg(test)]
    impl Service {
        pub fn in_a_test_block(&self) {}
    }
}

static COUNT: u8 = 0;

impl [u8] {
    pub fn slice(&self) {}
}
",
    ),
    (
        "crates/a/src/more.rs",
        r"
impl crate::Service {
    /// Builds one.
    pub fn new() -> Self {
        Self
    }
}

/// A store.
pub trait Store {
    /// Loads.
    fn load(&self) -> u8;

    /// Saves by default.
    fn save(&self) -> bool {
        true
    }

    #[cfg(test)]
    fn tested(&self);

    type Item;
}
",
    ),
];

#[test]
fn methods_are_collected_from_every_file_and_inline_module_of_the_crate() {
    // Arrange
    let files = parsed(&SPREAD);
    let through_more = Block {
        source: "crates/a/src/more.rs".to_string(),
        ..block("Service")
    };

    // Act
    let table = render(&block("Service"), &files).expect("methods render");
    let from_more = render(&through_more, &files).expect("methods render");
    let store = render(
        &Block {
            source: "crates/a/src/more.rs".to_string(),
            ..block("Store")
        },
        &files,
    )
    .expect("trait renders");

    // Assert
    let methods: Vec<String> = table
        .lines()
        .skip(2)
        .map(|line| cells(line).remove(0))
        .collect();
    assert_eq!(methods, ["`open`", "`nested`", "`new`"]);
    assert_eq!(from_more, table);
    assert_eq!(row(&table, "open")[1], "`id: u8`");
    assert_eq!(row(&table, "new")[1..3], ["", "`Self`"]);
    assert_eq!(row(&store, "load")[1], "`u8`");
    assert_eq!(
        row(&store, "save").last().map(String::as_str),
        Some("Saves by default.")
    );
    assert!(!store.contains("tested"), "{store}");
}

#[test]
fn a_type_that_is_missing_ambiguous_or_generated_by_a_macro_fails() {
    // Arrange
    let twice = parsed(&[
        ("crates/a/src/lib.rs", "pub enum Service {}"),
        (
            "crates/a/src/other.rs",
            "pub union Service { a: u8 }\npub type Service = u8;",
        ),
    ]);
    let wrong = Block {
        renderer: "fields".to_string(),
        ..block("Service")
    };
    let untargeted = Block {
        target: None,
        ..block("Service")
    };

    // Act
    let errors = [
        render_one("Gone", "impl Gone { pub fn f(&self) {} }"),
        render(&block("Service"), &twice),
        render_one(
            "Service",
            "pub struct Service;\nmod made {\n    define! { mod inner { pub struct Service; } }\n}",
        ),
        render_one(
            "Service",
            "pub struct Service;\nimpl Service {\n    accessors!(name);\n}",
        ),
        render_one("Service", "pub trait Service {\n    methods!();\n}"),
        render(&wrong, &twice),
        render(&untargeted, &twice),
    ];

    // Assert
    assert_eq!(
        errors,
        [
            Err(
                "the crate of crates/a/src/lib.rs defines no type or trait named `Gone` that can \
                 be read from source; a type a macro writes may not be seen"
                    .to_string()
            ),
            Err(
                "the crate of crates/a/src/lib.rs defines `Service` more than once, at \
                 crates/a/src/lib.rs:1, crates/a/src/other.rs:1, crates/a/src/other.rs:2; a table \
                 cannot tell them apart"
                    .to_string()
            ),
            Err(
                "the crate of crates/a/src/lib.rs defines `Service` more than once, at \
                 crates/a/src/lib.rs:1, crates/a/src/lib.rs:3; a table cannot tell them apart"
                    .to_string()
            ),
            Err(
                "crates/a/src/lib.rs:3: a block of `Service` calls `accessors!`, whose methods \
                 cannot be read from source"
                    .to_string()
            ),
            Err(
                "crates/a/src/lib.rs:2: a block of `Service` calls `methods!`, whose methods \
                 cannot be read from source"
                    .to_string()
            ),
            Err("unknown renderer `fields` for Rust source".to_string()),
            Err("`methods` names its type after `#`".to_string()),
        ]
    );
}

#[test]
fn a_block_that_the_table_cannot_list_or_a_file_that_does_not_hold_the_type_fails() {
    // Arrange
    let files = parsed(&[
        ("crates/a/src/lib.rs", "pub struct Service;"),
        ("crates/a/src/other.rs", "pub struct Other;"),
    ]);
    let elsewhere = Block {
        source: "crates/a/src/other.rs".to_string(),
        ..block("Service")
    };
    let unreached = Block {
        source: "crates/a/src/gone.rs".to_string(),
        ..block("Service")
    };

    // Act
    let errors =
        [
            render_one(
                "Service",
                "pub struct Service;\nfn build() {\n    impl Service {\n        pub fn f(&self) \
                 {}\n    }\n}",
            ),
            render_one(
                "Service",
                "pub struct Service;\nconst _: () = {\n    impl Service {}\n};",
            ),
            render_one(
                "Service",
                "pub struct Service;\nimpl Service {\n    pub fn get(&self) {}\n}\nimpl Service \
                 {\n    pub fn get(&self) {}\n}",
            ),
            render(&elsewhere, &files),
            render(&unreached, &files),
        ];

    // Assert
    assert_eq!(
        errors,
        [
            Err(
                "crates/a/src/lib.rs:3: an `impl Service` block inside a function or a constant \
                 cannot be listed; move it to module level"
                    .to_string()
            ),
            Err(
                "crates/a/src/lib.rs:3: an `impl Service` block inside a function or a constant \
                 cannot be listed; move it to module level"
                    .to_string()
            ),
            Err(
                "`Service` has two methods named `get`, at crates/a/src/lib.rs:3 and \
                 crates/a/src/lib.rs:6, as specialised or `cfg`-gated `impl` blocks write them; a \
                 table cannot tell them apart"
                    .to_string()
            ),
            Err(
                "crates/a/src/other.rs holds neither the definition of `Service` nor one of its \
                 `impl` blocks; name the file that does"
                    .to_string()
            ),
            Err(
                "crates/a/src/gone.rs is not in its crate's module tree: no `mod` declaration \
                 reaches it from `src/lib.rs`, `src/main.rs`, or `src/bin/`, or only tests \
                 compile it"
                    .to_string()
            ),
        ]
    );
}

/// Methods with each documentation shape the table reads.
const DOCUMENTED: &str = r"
pub struct Service;

impl Service {
    /// Opens a session. It waits for it:
    /// - for the lock,
    /// - for the worker.
    ///
    /// Later paragraphs are left out.
    ///
    /// # Errors
    /// Rejects:
    /// 1. an unknown session;
    /// 2. a closed one.
    ///
    /// ```sh
    /// # a comment, not a heading
    /// ```
    ///
    /// # Panics
    /// Never.
    pub fn open(&self) -> std::result::Result<Option<u8>, OpenError> {}

    /// ## Errors
    /// Fails.
    pub fn deeper(&self) -> Result<u8, E> {}

    pub fn bare(&self) -> Result {}

    pub fn slice(&self) -> &[u8] {}

    /// # Errors
    /// Fails.
    pub fn tagged(&self) -> Result<'static, u8, E> {}

    pub fn plain(&self) -> Vec<u8> {}

    pub fn read<'a, T: Into<String> + ?Sized>(&'a self, value: &'a T) -> Vec<&'a [u8]>
    where
        T: Clone,
    {
    }
}
";

#[test]
fn rows_show_parameters_results_errors_and_the_first_paragraph_with_lists_kept_readable() {
    // Arrange
    let files = parsed(&[("crates/a/src/lib.rs", DOCUMENTED)]);

    // Act
    let table = render(&block("Service"), &files).expect("methods render");

    // Assert
    assert_eq!(
        row(&table, "open"),
        [
            "`open`",
            "",
            "`Option<u8>`",
            "Rejects: an unknown session; a closed one. `sh # a comment, not a heading `",
            "Opens a session. It waits for it: for the lock; for the worker.",
        ]
    );
    assert_eq!(row(&table, "deeper")[2..4], ["`u8`", "Fails."]);
    assert_eq!(row(&table, "bare")[2], "`Result`");
    assert_eq!(row(&table, "slice")[2], "`&[u8]`");
    assert_eq!(row(&table, "tagged")[2], "`u8`");
    assert_eq!(row(&table, "plain")[2], "`Vec<u8>`");
    assert_eq!(
        row(&table, "read")[..3],
        [
            "`read<'a, T: Into<String> + ?Sized> where T: Clone,`",
            "`value: &'a T`",
            "`Vec<&'a [u8]>`",
        ]
    );
}

#[test]
fn a_fallible_method_without_errors_text_fails() {
    // Arrange
    let cases = [
        "pub fn f(&self) -> Result<u8, E> {}",
        "/// # Errors\n///\npub fn f(&self) -> Result<u8, E> {}",
    ];

    // Act
    let errors: Vec<String> = cases
        .iter()
        .map(|method| {
            let source = format!("pub struct Service;\nimpl Service {{\n{method}\n}}");
            let files = parsed(&[("crates/a/src/lib.rs", &source)]);

            render(&block("Service"), &files).expect_err("the method fails")
        })
        .collect();

    // Assert
    let undocumented = |line: usize| {
        format!(
            "crates/a/src/lib.rs:{line}: `f` returns a `Result` but its doc comment has no `# \
             Errors` section, or an empty one"
        )
    };
    assert_eq!(errors, [undocumented(3), undocumented(5)]);
}
