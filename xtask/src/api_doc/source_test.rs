//! Method tables from Rust source: collecting a type's methods across a
//! crate, how each is called, and what it returns.

use super::render;
use crate::api_doc::block::Block;
use crate::api_doc::module_tree::ModuleFile;

/// Returns a `methods` block for `target`, named through
/// `crates/a/src/lib.rs`.
fn block(target: &str) -> Block {
    Block {
        body: 0..0,
        hidden: false,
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
            conditions: Vec::new(),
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
        r#"
/// A service.
pub struct Service;

#[cfg(test)]
pub struct Service;

impl Service {
    /// Opens it.
    pub fn open(&self, id: u8) {}

    pub(crate) fn internal(&self) {}

    #[cfg(feature = "extra")]
    /// Only with a feature.
    pub fn extra(&self) {}

    #[doc(hidden)]
    pub fn hidden(&self) {}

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
        pub fn nested(&mut self) {}
    }
}

#[cfg(feature = "gated")]
impl Service {
    pub fn gated(&self) {}
}

#[cfg(unix)]
mod platform {
    impl super::Service {
        pub fn on_unix(&self) {}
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
"#,
    ),
    (
        "crates/a/src/more.rs",
        r"
impl crate::Service {
    /// Builds one.
    pub const fn new() -> Self {
        Self
    }

    /// Consumes it.
    pub unsafe fn into_parts(self: Box<Self>) {}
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
    let mut files = parsed(&SPREAD);
    files.extend(parsed(&[(
        "crates/a/src/behind.rs",
        "impl crate::Service {\n    pub fn far(&self) {}\n}",
    )]));
    files[2].conditions = vec!["feature = \"far\"".parse().expect("the condition parses")];
    let with_hidden = Block {
        hidden: true,
        omit: vec!["open".to_string()],
        ..block("Service")
    };
    let through_more = Block {
        source: "crates/a/src/more.rs".to_string(),
        ..block("Service")
    };

    // Act
    let table = render(&block("Service"), &files).expect("methods render");
    let from_more = render(&through_more, &files).expect("methods render");
    let hidden = render(&with_hidden, &files).expect("methods render");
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
    assert_eq!(
        methods,
        [
            "`open`",
            "`extra` (only with `feature = \"extra\"`)",
            "`nested`",
            "`gated` (only with `feature = \"gated\"`)",
            "`on_unix` (only with `unix`)",
            "`new` (const)",
            "`into_parts` (unsafe)",
            "`far` (only with `feature = \"far\"`)",
        ]
    );
    assert_eq!(from_more, table);
    assert_eq!(row(&table, "open")[1], "`&self`; `id: u8`");
    assert_eq!(row(&table, "nested")[1], "`&mut self`");
    assert_eq!(row(&table, "new")[1..3], ["", "`Self`"]);
    assert_eq!(row(&table, "into_parts")[1], "`self: Box<Self>`");
    assert!(hidden.contains("| `hidden`"), "{hidden}");
    assert!(!hidden.contains("| `open`"), "{hidden}");
    assert_eq!(row(&store, "load")[1..3], ["`&self`", "`u8`"]);
    assert_eq!(
        row(&store, "save").last().map(String::as_str),
        Some("Saves by default.")
    );
    assert!(!store.contains("tested"), "{store}");
}

#[test]
fn a_macro_that_writes_other_types_does_not_make_a_type_ambiguous() {
    // Arrange
    // Each macro call names `Service` after something that ends the definition
    // before it: another name, a group, or punctuation.
    let source = r"
        pub struct Service;
        impl Service {
            pub fn open(&self) {}
        }
        define! { mod inner { pub struct Other Service } }
        register!(struct { Service } Service);
        convert!(struct => Service);
    ";

    // Act
    let table = render_one("Service", source).expect("methods render");

    // Assert
    assert_eq!(row(&table, "open")[1], "`&self`");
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

/// Methods with each return shape the table reads.
const RESULTS: &str = r"
pub struct Service;

/// Errors of the crate.
pub type Result<T> = std::result::Result<T, ServiceError>;

pub type SessionResult<T> = core::result::Result<T, SessionError>;

pub type Plain = core::result::Result<u8, PlainError>;

pub type Bytes = Vec<u8>;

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
    pub async fn two(&self) -> std::result::Result<Option<u8>, OpenError> {}

    /// ## Errors
    /// Fails.
    pub fn io(&self) -> io::Result<u8> {}

    /// # Errors
    /// Fails.
    pub fn format(&self) -> fmt::Result {}

    /// # Errors
    /// Fails.
    pub fn aliased(&self) -> Result<u8> {}

    /// # Errors
    /// Fails.
    pub fn named(&self) -> SessionResult<u8> {}

    /// # Errors
    /// Fails.
    pub fn plain(&self) -> Plain {}

    pub fn bytes(&self) -> Bytes {}

    /// # Errors
    /// Fails.
    pub fn future(&self) -> impl Future<Output = Result<u8>> + Send {}

    /// # Errors
    /// Fails.
    pub fn boxed(&self) -> Pin<Box<dyn Future<Output = Result<u8>> + Send + '_>> {}

    /// # Errors
    /// Fails.
    pub fn boxed_future(&self) -> BoxFuture<'_, Result<u8>> {}

    pub fn untyped(&self) -> Box<dyn Fn() + Send> {}

    pub fn parenthesized(&self) -> (impl Future<Output = u8>) {}

    pub fn other_bound(&self) -> impl Future + Iterator<Item = u8> {}

    pub fn untagged(&self) -> impl Future<u8> {}

    pub fn lifetime_first(&self) -> impl 'static + Send {}

    pub fn read<'a, T: Into<String> + ?Sized>(&'a self, value: &'a T) -> Vec<&'a [u8]>
    where
        T: Clone,
    {
    }
}
";

#[test]
fn returns_show_the_success_type_and_errors_the_error_type_with_lists_kept_readable() {
    // Arrange
    let files = parsed(&[("crates/a/src/lib.rs", RESULTS)]);

    // Act
    let table = render(&block("Service"), &files).expect("methods render");

    // Assert
    assert_eq!(
        row(&table, "two"),
        [
            "`two` (async)",
            "`&self`",
            "`Option<u8>`",
            "`OpenError`: Rejects: an unknown session; a closed one. `sh # a comment, not a \
             heading `",
            "Opens a session. It waits for it: for the lock; for the worker.",
        ]
    );
    let returns = |method: &str| row(&table, method)[2..4].join(" / ");
    assert_eq!(returns("io"), "`u8` / `io::Error`: Fails.");
    assert_eq!(returns("format"), "`()` / `fmt::Error`: Fails.");
    assert_eq!(returns("aliased"), "`u8` / `ServiceError`: Fails.");
    assert_eq!(returns("named"), "`u8` / `SessionError`: Fails.");
    assert_eq!(returns("plain"), "`u8` / `PlainError`: Fails.");
    assert_eq!(returns("bytes"), "`Bytes` / ");
    assert_eq!(row(&table, "future")[0], "`future` (async)");
    assert_eq!(returns("future"), "`u8` / `ServiceError`: Fails.");
    assert_eq!(returns("boxed"), "`u8` / `ServiceError`: Fails.");
    assert_eq!(returns("boxed_future"), "`u8` / `ServiceError`: Fails.");
    assert_eq!(row(&table, "parenthesized")[0], "`parenthesized` (async)");
    assert_eq!(row(&table, "other_bound")[0], "`other_bound`");
    assert_eq!(row(&table, "untagged")[0], "`untagged`");
    assert_eq!(row(&table, "lifetime_first")[0], "`lifetime_first`");
    assert_eq!(
        row(&table, "read")[..3],
        [
            "`read<'a, T: Into<String> + ?Sized> where T: Clone`",
            "`&'a self`; `value: &'a T`",
            "`Vec<&'a [u8]>`",
        ]
    );
}

#[test]
fn results_whose_errors_cannot_be_told_or_are_not_documented_fail() {
    // Arrange
    let cases = [
        "/// # Errors\n/// Fails.\npub fn f(&self) -> Result<u8> {}",
        "/// # Errors\n/// Fails.\npub fn f(&self) -> Short<u8> {}",
        "/// # Errors\n/// Fails.\npub fn f(&self) -> Pair<u8> {}",
        "pub fn f(&self) -> std::result::Result<u8, E> {}",
        "/// # Errors\n///\npub fn f(&self) -> std::result::Result<u8, E> {}",
    ];
    let aliases = "pub type Short = core::result::Result<u8>;\npub type Pair<T> = \
                   core::result::Result<u8, E>;\n";

    // Act
    let errors: Vec<String> = cases
        .iter()
        .map(|method| {
            let source = format!("pub struct Service;\n{aliases}impl Service {{\n{method}\n}}");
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
    assert_eq!(
        errors,
        [
            "crates/a/src/lib.rs:7: `f`: cannot tell the error type of `Result<u8>`".to_string(),
            "crates/a/src/lib.rs:7: `f`: cannot tell the error type of the alias `Short`"
                .to_string(),
            "crates/a/src/lib.rs:7: `f`: cannot tell the success type of the alias `Pair`"
                .to_string(),
            undocumented(5),
            undocumented(7),
        ]
    );
}

/// Requests of every shape a parameter can name.
const REQUESTS: &str = r"
pub struct Service;
pub struct OpenRequest {
    pub id: u8,
    pub note: Option<String>,
    secret: u8,
}
pub struct OnlyRequest {
    pub id: u8,
}
pub struct SealedRequest {
    secret: u8,
}
pub struct EmptyRequest;
pub struct BracedRequest {}
pub struct TupleRequest(pub u8);
pub enum EnumRequest {}
impl Service {
    pub fn open(
        &self,
        request: crate::OpenRequest,
        borrowed: &OnlyRequest,
        maybe: Option<SealedRequest>,
        empty: EmptyRequest,
        braced: BracedRequest,
        mut count: usize,
    ) {
    }

    pub fn others<TRequest>(
        &self,
        tuple: TupleRequest,
        variant: EnumRequest,
        foreign: http::Request<Vec<u8>>,
        missing: GoneRequest,
        generic: TRequest,
        bare: Option,
    ) {
    }
}
";

#[test]
fn request_parameters_list_their_fields_or_say_they_are_not_expanded() {
    // Arrange
    let files = parsed(&[("crates/a/src/lib.rs", REQUESTS)]);

    // Act
    let table = render(&block("Service"), &files).expect("methods render");

    // Assert
    assert_eq!(
        row(&table, "open")[1],
        "`&self`; `request: OpenRequest` with `id: u8`, `note: Option<String>` and 1 private; \
         `borrowed: &OnlyRequest` with `id: u8`; `maybe: Option<SealedRequest>` with 1 private; \
         `empty: EmptyRequest`; `braced: BracedRequest`; `count: usize`"
    );
    assert_eq!(
        row(&table, "others")[1],
        "`&self`; `tuple: TupleRequest` (fields not expanded); `variant: EnumRequest` (fields not \
         expanded); `foreign: http::Request<Vec<u8>>` (fields not expanded); `missing: \
         GoneRequest` (fields not expanded); `generic: TRequest` (fields not expanded); `bare: \
         Option`"
    );
}
