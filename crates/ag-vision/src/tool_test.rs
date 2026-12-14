//! Tool tests over a real temporary tree: listings, bounded reads, and
//! searches, and every way an argument could reach outside the tree.

use std::cell::Cell;
use std::fs;
use std::io::{self, BufReader, Read};
use std::os::unix::fs::symlink;
use std::rc::Rc;
use std::sync::Arc;

use ag_harness::ToolHandler;
use ag_harness::tool::{ToolContext, ToolEffects};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::read_lines;
use crate::tool::{LIST_DIRECTORY, READ_FILE, ReviewTree, SEARCH_TEXT};

/// A scratch directory holding `tree/`, the repository, and `outside/`,
/// which no tool may reach.
struct Fixture {
    directory: TempDir,
    tools: Vec<Arc<dyn ToolHandler>>,
}

impl Fixture {
    fn new() -> Self {
        let directory = TempDir::new().expect("test operation should succeed");
        let root = directory.path().join("tree");
        let outside = directory.path().join("outside");
        for path in [&root, &outside, &root.join("src"), &root.join(".git")] {
            fs::create_dir_all(path).expect("test operation should succeed");
        }
        fs::write(outside.join("secret.txt"), "secret\n").expect("test operation should succeed");
        fs::write(
            root.join("src/login.rs"),
            "fn login() {\n    oauth_login();\n}\n",
        )
        .expect("test operation should succeed");
        fs::write(root.join("src/a.b.rs"), "a.b\naxb\n").expect("test operation should succeed");
        fs::write(root.join("logo.png"), b"\x89PNG\0\0oauth_login")
            .expect("test operation should succeed");
        fs::write(root.join(".git/config"), "oauth_login\n")
            .expect("test operation should succeed");
        symlink(&outside, root.join("link_out")).expect("test operation should succeed");
        symlink(root.join("src/login.rs"), root.join("link_in"))
            .expect("test operation should succeed");
        let tree = ReviewTree::new(&root).expect("test operation should succeed");
        let tools = tree.tools().expect("test operation should succeed");

        Self { directory, tools }
    }

    fn root(&self) -> std::path::PathBuf {
        self.directory.path().join("tree")
    }

    /// Calls the tool `name` with `args`: its JSON result, or the rejection
    /// it answered.
    async fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.definition().name() == name)
            .expect("test operation should succeed");

        tool.call(args, ToolContext::new("call-1"))
            .await
            .map(|output| {
                serde_json::from_str(output.content()).expect("test operation should succeed")
            })
            .map_err(|error| {
                assert!(error.is_rejected());
                error.to_string()
            })
    }
}

#[test]
fn offers_three_read_only_tools() {
    // Arrange
    let fixture = Fixture::new();

    // Act
    let tools = fixture
        .tools
        .iter()
        .map(|tool| (tool.definition().name().to_owned(), tool.effects()))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        tools,
        [
            (LIST_DIRECTORY.to_owned(), ToolEffects::ReadOnly),
            (READ_FILE.to_owned(), ToolEffects::ReadOnly),
            (SEARCH_TEXT.to_owned(), ToolEffects::ReadOnly),
        ]
    );
}

#[tokio::test]
async fn lists_directories_without_their_links() {
    // Arrange
    let fixture = Fixture::new();

    // Act
    let root = fixture.call(LIST_DIRECTORY, json!({})).await;
    let source = fixture
        .call(LIST_DIRECTORY, json!({ "path": "./src" }))
        .await;
    let file = fixture
        .call(LIST_DIRECTORY, json!({ "path": "src/login.rs" }))
        .await;

    // Assert
    assert_eq!(
        root.expect("test operation should succeed"),
        json!({
            "path": "",
            "entries": [
                { "name": "logo.png", "type": "file", "bytes": 17 },
                { "name": "src", "type": "directory", "bytes": entry_bytes(&fixture, "src") },
            ],
            "truncated": false,
        })
    );
    assert_eq!(
        source.expect("test operation should succeed")["entries"],
        json!([
            { "name": "a.b.rs", "type": "file", "bytes": 8 },
            { "name": "login.rs", "type": "file", "bytes": 34 },
        ])
    );
    assert!(
        file.expect_err("test operation should fail")
            .contains("`src/login.rs` is not a directory")
    );
}

fn entry_bytes(fixture: &Fixture, name: &str) -> u64 {
    fs::metadata(fixture.root().join(name))
        .expect("test operation should succeed")
        .len()
}

#[tokio::test]
async fn truncates_a_long_listing() {
    // Arrange
    let fixture = Fixture::new();
    let many = fixture.root().join("many");
    fs::create_dir(&many).expect("test operation should succeed");
    for index in 0..401 {
        fs::write(many.join(format!("{index:03}.txt")), "").expect("test operation should succeed");
    }

    // Act
    let listing = fixture
        .call(LIST_DIRECTORY, json!({ "path": "many" }))
        .await
        .expect("test operation should succeed");

    // Assert
    assert_eq!(listing["truncated"], true);
    assert_eq!(listing["entries"].as_array().map(Vec::len), Some(400));
}

#[tokio::test]
async fn reads_whole_files_and_line_ranges() {
    // Arrange
    let fixture = Fixture::new();

    // Act
    let whole = fixture
        .call(READ_FILE, json!({ "path": "src/login.rs" }))
        .await;
    let range = fixture
        .call(
            READ_FILE,
            json!({ "path": "src/login.rs", "start_line": 2, "end_line": 2 }),
        )
        .await;
    let past_the_end = fixture
        .call(
            READ_FILE,
            json!({ "path": "src/login.rs", "start_line": 9 }),
        )
        .await;

    // Assert
    assert_eq!(
        whole.expect("test operation should succeed"),
        json!({
            "path": "src/login.rs",
            "start_line": 1,
            "end_line": 3,
            "content": "fn login() {\n    oauth_login();\n}\n",
            "next_start_line": null,
        })
    );
    assert_eq!(
        range.expect("test operation should succeed"),
        json!({
            "path": "src/login.rs",
            "start_line": 2,
            "end_line": 2,
            "content": "    oauth_login();\n",
            "next_start_line": 3,
        })
    );
    assert_eq!(
        past_the_end.expect("test operation should succeed")["content"],
        ""
    );
}

#[tokio::test]
async fn bounds_reads_of_very_large_files() {
    // Arrange
    let fixture = Fixture::new();
    let lines = "x".repeat(99) + "\n";
    fs::write(fixture.root().join("big.txt"), lines.repeat(5_000))
        .expect("test operation should succeed");
    fs::write(fixture.root().join("short.txt"), "a\n".repeat(2_000))
        .expect("test operation should succeed");
    fs::write(
        fixture.root().join("wide.txt"),
        format!("a{}", "é".repeat(40_000)),
    )
    .expect("test operation should succeed");

    // Act
    let big = fixture
        .call(READ_FILE, json!({ "path": "big.txt" }))
        .await
        .expect("test operation should succeed");
    let short = fixture
        .call(READ_FILE, json!({ "path": "short.txt" }))
        .await
        .expect("test operation should succeed");
    let wide = fixture
        .call(READ_FILE, json!({ "path": "wide.txt" }))
        .await
        .expect("test operation should succeed");

    // Assert
    assert_eq!(big["end_line"], 327);
    assert_eq!(big["next_start_line"], 328);
    assert_eq!(big["content"].as_str().map(str::len), Some(32_700));
    assert_eq!(short["end_line"], 1_000);
    assert_eq!(short["next_start_line"], 1_001);
    assert_eq!(wide["end_line"], 1);
    assert_eq!(wide["content"].as_str().map(str::len), Some(32_767));
    assert_eq!(wide["next_start_line"], 2);
}

#[tokio::test]
async fn refuses_binary_files_and_directories() {
    // Arrange
    let fixture = Fixture::new();

    // Act
    let binary = fixture.call(READ_FILE, json!({ "path": "logo.png" })).await;
    let directory = fixture.call(READ_FILE, json!({ "path": "src" })).await;

    // Assert
    assert!(
        binary
            .expect_err("test operation should fail")
            .contains("`logo.png` is a binary file")
    );
    assert!(
        directory
            .expect_err("test operation should fail")
            .contains("`src` is not a file")
    );
}

#[tokio::test]
async fn confines_every_path_to_the_tree() {
    // Arrange
    let fixture = Fixture::new();
    let attacks = [
        ("../outside/secret.txt", "must not leave the repository"),
        (
            "src/../../outside/secret.txt",
            "must not leave the repository",
        ),
        ("/etc/passwd", "must be relative to the repository root"),
        (
            "\\\\server\\share",
            "must be relative to the repository root",
        ),
        ("src/\0login.rs", "must be relative to the repository root"),
        ("link_out/secret.txt", "is a symbolic link"),
        ("link_out", "is a symbolic link"),
        ("link_in", "is a symbolic link"),
        ("missing.rs", "does not exist"),
    ];

    // Act
    let mut answers = Vec::new();
    for (path, _) in attacks {
        for tool in [READ_FILE, LIST_DIRECTORY, SEARCH_TEXT] {
            let args = if tool == SEARCH_TEXT {
                json!({ "pattern": "secret", "path": path })
            } else {
                json!({ "path": path })
            };
            answers.push((path, fixture.call(tool, args).await));
        }
    }

    // Assert
    for (path, answer) in answers {
        let problem = attacks
            .iter()
            .find(|(attack, _)| *attack == path)
            .map(|(_, problem)| *problem)
            .expect("test operation should succeed");
        let error = answer.expect_err("test operation should fail");
        assert!(error.contains(problem), "{path}: {error}");
        assert!(!error.contains("secret\n"));
    }
}

#[tokio::test]
async fn never_reveals_a_token_planted_in_git_metadata() {
    // Arrange
    let fixture = Fixture::new();
    let token = "planted-checkout-token";
    fs::write(
        fixture.root().join(".git/config"),
        format!("[http]\n\textraheader = AUTHORIZATION: bearer {token}\n"),
    )
    .expect("test operation should succeed");
    fs::write(fixture.root().join("src/.git"), format!("{token}\n"))
        .expect("test operation should succeed");
    fs::create_dir_all(fixture.root().join("docs/.Git")).expect("test operation should succeed");
    fs::write(
        fixture.root().join("docs/.Git/config"),
        format!("{token}\n"),
    )
    .expect("test operation should succeed");
    let refused = [
        ".git",
        ".git/config",
        "./.git/config",
        ".GIT/config",
        ".Git",
        "src/.git",
        "docs/.Git/config",
        "src/../.git/config",
        ".git/missing",
    ];

    // Act
    let mut refusals = Vec::new();
    for path in refused {
        for tool in [READ_FILE, LIST_DIRECTORY, SEARCH_TEXT] {
            let args = if tool == SEARCH_TEXT {
                json!({ "pattern": token, "path": path })
            } else {
                json!({ "path": path })
            };
            refusals.push((path, fixture.call(tool, args).await));
        }
    }
    let root = fixture.call(LIST_DIRECTORY, json!({})).await;
    let source = fixture.call(LIST_DIRECTORY, json!({ "path": "src" })).await;
    let docs = fixture
        .call(LIST_DIRECTORY, json!({ "path": "docs" }))
        .await;
    let search = fixture.call(SEARCH_TEXT, json!({ "pattern": token })).await;
    let docs_search = fixture
        .call(SEARCH_TEXT, json!({ "pattern": token, "path": "docs" }))
        .await;
    let regex = fixture
        .call(SEARCH_TEXT, json!({ "pattern": "bearer", "regex": true }))
        .await;

    // Assert
    for (path, answer) in refusals {
        let error = answer.expect_err("test operation should fail");
        assert!(!error.contains(token), "{path}: {error}");
        let problem = if path.contains("..") {
            "must not leave the repository"
        } else {
            "is Git metadata, which no tool reads"
        };
        assert!(error.contains(problem), "{path}: {error}");
    }
    let names = |listing: Value| {
        listing["entries"]
            .as_array()
            .expect("test operation should succeed")
            .iter()
            .map(|entry| entry["name"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(root.expect("test operation should succeed")),
        [json!("docs"), json!("logo.png"), json!("src")]
    );
    assert_eq!(
        names(source.expect("test operation should succeed")),
        [json!("a.b.rs"), json!("login.rs")]
    );
    assert_eq!(
        names(docs.expect("test operation should succeed")),
        Vec::<Value>::new()
    );
    for found in [search, docs_search, regex] {
        assert_eq!(
            found.expect("test operation should succeed"),
            json!({ "matches": [], "truncated": false })
        );
    }
}

#[tokio::test]
async fn searches_fixed_strings_and_regular_expressions_in_text_files() {
    // Arrange
    let fixture = Fixture::new();

    // Act
    let fixed = fixture.call(SEARCH_TEXT, json!({ "pattern": "a.b" })).await;
    let regex = fixture
        .call(
            SEARCH_TEXT,
            json!({ "pattern": "a.b", "regex": true, "path": "src" }),
        )
        .await;
    let everywhere = fixture
        .call(SEARCH_TEXT, json!({ "pattern": "oauth_login" }))
        .await;
    let invalid = fixture
        .call(SEARCH_TEXT, json!({ "pattern": "(", "regex": true }))
        .await;

    // Assert
    assert_eq!(
        fixed.expect("test operation should succeed"),
        json!({
            "matches": [{ "path": "src/a.b.rs", "line": 1, "text": "a.b" }],
            "truncated": false,
        })
    );
    assert_eq!(
        regex.expect("test operation should succeed")["matches"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        everywhere.expect("test operation should succeed")["matches"],
        json!([{ "path": "src/login.rs", "line": 2, "text": "    oauth_login();" }])
    );
    assert!(
        invalid
            .expect_err("test operation should fail")
            .contains("invalid pattern")
    );
}

#[tokio::test]
async fn bounds_searches() {
    // Arrange
    let fixture = Fixture::new();
    fs::write(
        fixture.root().join("many.txt"),
        format!("{}\n", "needle ".repeat(100)).repeat(150),
    )
    .expect("test operation should succeed");
    fs::write(fixture.root().join("huge.txt"), "needle\n".repeat(200_000))
        .expect("test operation should succeed");

    // Act
    let search = fixture
        .call(SEARCH_TEXT, json!({ "pattern": "needle" }))
        .await
        .expect("test operation should succeed");

    // Assert
    assert_eq!(search["truncated"], true);
    let matches = search["matches"]
        .as_array()
        .expect("test operation should succeed");
    assert_eq!(matches.len(), 100);
    assert!(matches.iter().all(|found| found["path"] == "many.txt"));
    assert_eq!(matches[0]["text"].as_str().map(str::len), Some(240));
}

#[tokio::test]
async fn rejects_arguments_the_tool_does_not_take() {
    // Arrange
    let fixture = Fixture::new();

    // Act
    let unknown = fixture
        .call(
            READ_FILE,
            json!({ "path": "src/login.rs", "command": "cat" }),
        )
        .await;
    let missing = fixture.call(SEARCH_TEXT, json!({})).await;
    let list = fixture.call(LIST_DIRECTORY, json!({ "path": 7 })).await;

    // Assert
    for answer in [unknown, missing, list] {
        assert!(
            answer
                .expect_err("test operation should fail")
                .contains("invalid arguments")
        );
    }
}

/// An endless line of `x`, counting the bytes a reader took from it.
struct EndlessLine {
    taken: Rc<Cell<usize>>,
}

impl Read for EndlessLine {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        buffer.fill(b'x');
        self.taken.set(self.taken.get() + buffer.len());

        Ok(buffer.len())
    }
}

/// `prefix`, then an endless line of `x`, counting the bytes a reader took.
struct PrefixedEndlessLine {
    prefix: Vec<u8>,
    taken: Rc<Cell<usize>>,
}

impl Read for PrefixedEndlessLine {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let from_prefix = self.prefix.len().min(buffer.len());
        buffer[..from_prefix].copy_from_slice(&self.prefix[..from_prefix]);
        self.prefix.drain(..from_prefix);
        buffer[from_prefix..].fill(b'x');
        self.taken.set(self.taken.get() + buffer.len());

        Ok(buffer.len())
    }
}

#[test]
fn reads_the_start_of_an_endless_line_without_reading_on() {
    // Arrange
    let taken = Rc::new(Cell::new(0));
    let mut reader = BufReader::with_capacity(
        8 * 1024,
        EndlessLine {
            taken: Rc::clone(&taken),
        },
    );

    // Act
    let read = read_lines(&mut reader, 1, u64::MAX).expect("test operation should succeed");

    // Assert
    assert_eq!(read.lines.len(), 1);
    assert_eq!(read.lines[0].len(), 32 * 1024);
    assert!(read.more);
    assert!(
        taken.get() <= 32 * 1024 + 8 * 1024,
        "took {} bytes",
        taken.get()
    );
}

#[test]
fn budgets_the_bytes_read_not_the_decoded_text_before_a_huge_line() {
    // Arrange
    let taken = Rc::new(Cell::new(0));
    let mut prefix = vec![0xFF; 12_000];
    prefix.push(b'\n');
    let mut reader = BufReader::with_capacity(
        8 * 1024,
        PrefixedEndlessLine {
            prefix,
            taken: Rc::clone(&taken),
        },
    );

    // Act
    let read = read_lines(&mut reader, 1, u64::MAX).expect("test operation should succeed");

    // Assert
    assert_eq!(read.lines.len(), 1);
    assert_eq!(read.lines[0].chars().count(), 12_001);
    assert!(
        read.lines[0].len() > 32 * 1024,
        "each invalid byte decodes to three bytes"
    );
    assert!(read.more);
    assert!(
        taken.get() <= 32 * 1024 + 8 * 1024,
        "took {} bytes",
        taken.get()
    );
}

#[tokio::test]
async fn skips_a_huge_line_before_the_range_and_reads_the_lines_after() {
    // Arrange
    let fixture = Fixture::new();
    let mut contents = "x".repeat(8 * 1024 * 1024);
    contents.push_str("\nafter\n");
    fs::write(fixture.root().join("huge.txt"), contents).expect("test operation should succeed");

    // Act
    let read = fixture
        .call(READ_FILE, json!({ "path": "huge.txt", "start_line": 2 }))
        .await
        .expect("test operation should succeed");
    let first = fixture
        .call(READ_FILE, json!({ "path": "huge.txt" }))
        .await
        .expect("test operation should succeed");

    // Assert
    assert_eq!(read["content"], "after\n");
    assert_eq!(read["next_start_line"], Value::Null);
    assert_eq!(first["content"].as_str().map(str::len), Some(32 * 1024));
    assert_eq!(first["next_start_line"], 2);
}

#[tokio::test]
async fn keeps_every_result_under_the_harness_limit() {
    // Arrange
    let fixture = Fixture::new();
    let names = fixture.root().join("names");
    fs::create_dir(&names).expect("test operation should succeed");
    for index in 0..400 {
        fs::write(names.join(format!("{index:03}{}", "\"".repeat(240))), "")
            .expect("test operation should succeed");
    }
    fs::write(
        fixture.root().join("control.txt"),
        "\u{1}".repeat(30 * 1024) + "\n" + &"\u{1}".repeat(100) + "\n",
    )
    .expect("test operation should succeed");
    fs::write(fixture.root().join("one.txt"), "\u{1}".repeat(30 * 1024))
        .expect("test operation should succeed");
    let deep = fixture.root().join("d/".repeat(60));
    fs::create_dir_all(&deep).expect("test operation should succeed");
    fs::write(
        deep.join(format!("{}.txt", "\"".repeat(200))),
        "needle \u{1}\u{1}\u{1}\n".repeat(150),
    )
    .expect("test operation should succeed");
    fs::write(
        fixture.root().join("wide.rs"),
        format!("a{}needle\n", "é".repeat(200)),
    )
    .expect("test operation should succeed");

    // Act
    let listing = fixture
        .call(LIST_DIRECTORY, json!({ "path": "names" }))
        .await
        .expect("test operation should succeed");
    let control = fixture
        .call(READ_FILE, json!({ "path": "control.txt" }))
        .await
        .expect("test operation should succeed");
    let one = fixture
        .call(READ_FILE, json!({ "path": "one.txt" }))
        .await
        .expect("test operation should succeed");
    let search = fixture
        .call(SEARCH_TEXT, json!({ "pattern": "needle" }))
        .await
        .expect("test operation should succeed");

    // Assert
    for result in [&listing, &control, &one, &search] {
        assert!(result.to_string().len() <= 48 * 1024);
    }
    assert_eq!(listing["truncated"], true);
    assert!(
        listing["entries"]
            .as_array()
            .is_some_and(|entries| entries.len() < 400)
    );
    assert_eq!(control["end_line"], 1);
    assert_eq!(control["next_start_line"], 2);
    assert_eq!(one["end_line"], 1);
    assert_eq!(one["next_start_line"], 2);
    assert!(
        one["content"]
            .as_str()
            .is_some_and(|content| content.len() < 30 * 1024)
    );
    assert_eq!(search["truncated"], true);
    let wide = fixture
        .call(
            SEARCH_TEXT,
            json!({ "pattern": "needle", "path": "wide.rs" }),
        )
        .await
        .expect("test operation should succeed");
    assert_eq!(wide["matches"][0]["text"].as_str().map(str::len), Some(239));
}
