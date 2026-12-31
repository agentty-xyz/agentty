use std::process::Command;

use tempfile::TempDir;

use super::*;

const GUIDE_TEXT: &str = "# Guide\n";
const BUILT: &str = "crates/x/src/tool.rs#list";

/// Returns a Git checkout whose inventory lists the guide `AGENTS.md` and an
/// instruction Rust code builds, each with a case a test source names.
fn checkout() -> TempDir {
    let root = tempfile::tempdir().expect("temporary directory");
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(root.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .status()
        .expect("git");
    assert!(status.success());
    write(&root, "AGENTS.md", GUIDE_TEXT);
    write(&root, "crates/x/src/tool.rs", "/// A `[harness]` note.\n");
    write(
        &root,
        "crates/x/tests/case.rs",
        "const CASES: [&str; 2] = [\"guide-case\", \"built-case\"];\n",
    );
    let guide = entry(
        "AGENTS.md",
        &inventory::digest(GUIDE_TEXT.as_bytes()),
        "guide-case",
    );
    write(
        &root,
        INVENTORY,
        &(guide + &entry(BUILT, "ab", "built-case")),
    );

    root
}

fn entry(source: &str, sha256: &str, case: &str) -> String {
    format!(
        "[[instruction]]\nid = \"{source}\"\nkind = \"guide\"\nsource = \"{source}\"\nowner = \
         \"x\"\nsha256 = \"{sha256}\"\ncases = [\"{case}\"]\n\n"
    )
}

fn write(root: &TempDir, relative: &str, text: &str) {
    let path = root.path().join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("directory");
    fs::write(path, text).expect("file");
}

fn checked(root: &TempDir) -> Result<usize, String> {
    check(Path::new("git"), root.path())
}

#[test]
fn a_listed_instruction_with_its_hash_and_case_passes() {
    // Arrange
    let root = checkout();

    // Act
    let outcome = checked(&root);

    // Assert
    assert_eq!(outcome, Ok(2));
}

/// An instruction file of each kind the inventory lists.
const KINDS: [&str; 5] = [
    "crates/x/AGENTS.md",
    "skills/validate/SKILL.md",
    "crates/x/src/template/note.txt",
    "crates/ag-session/src/agents/planner/agent.md",
    "crates/ag-harness/src/harness_test/builtin_definitions.json",
];

/// Lists `source` in the inventory of `root` with the hash of `text`.
fn list(root: &TempDir, source: &str, text: &str) {
    let listed = read(root.path(), INVENTORY).expect("inventory");
    let added = entry(source, &inventory::digest(text.as_bytes()), "guide-case");
    write(root, INVENTORY, &(listed + &added));
}

#[test]
fn an_unlisted_instruction_of_any_kind_fails() {
    for source in KINDS {
        // Arrange
        let root = checkout();
        write(&root, source, "text");

        // Act
        let unlisted = checked(&root).expect_err(source);
        list(&root, source, "text");
        let listed = checked(&root);

        // Assert
        assert!(unlisted.contains(source), "{unlisted}");
        assert_eq!(unlisted.lines().count(), 2, "{unlisted}");
        assert_eq!(listed, Ok(3), "{source}");
    }
}

#[test]
fn an_edited_instruction_of_any_kind_with_an_old_hash_fails() {
    for source in KINDS {
        // Arrange
        let root = checkout();
        write(&root, source, "edited");
        list(&root, source, "text");

        // Act
        let error = checked(&root).expect_err(source);

        // Assert
        assert!(error.contains(source), "{error}");
        assert!(error.contains(&inventory::digest(b"edited")), "{error}");
        assert_eq!(error.lines().count(), 2, "{error}");
    }
}

#[test]
fn an_instruction_of_any_kind_without_a_case_fails() {
    for source in KINDS {
        // Arrange
        let root = checkout();
        write(&root, source, "text");
        let listed = read(root.path(), INVENTORY).expect("inventory");
        let added = entry(source, &inventory::digest(b"text"), "guide-case")
            .replace("cases = [\"guide-case\"]\n", "");
        write(&root, INVENTORY, &(listed + &added));

        // Act
        let error = checked(&root).expect_err(source);

        // Assert
        assert!(
            error.contains(&format!("entry `{source}` has no case")),
            "{error}"
        );
        assert_eq!(error.lines().count(), 2, "{error}");
    }
}

#[test]
fn a_case_no_test_source_names_fails() {
    // Arrange: a name in production code, in a longer literal, or in a
    // comment is no case.
    let root = checkout();
    write(
        &root,
        "crates/x/tests/case.rs",
        "// const OLD: &str = \"guide-case\";\nconst CASES: [&str; 2] = [\"guide-case-2\", \
         \"built-case\"];\n",
    );
    write(
        &root,
        "crates/x/src/lib.rs",
        "const NAME: &str = \"guide-case\";\n",
    );

    // Act
    let error = checked(&root).expect_err("an unknown case");

    // Assert
    assert!(error.contains("guide-case"), "{error}");
    assert!(!error.contains("built-case"), "{error}");
}

#[test]
fn an_instruction_whose_rust_source_is_gone_fails() {
    // Arrange
    let root = checkout();
    fs::remove_file(root.path().join("crates/x/src/tool.rs")).expect("source");

    // Act
    let error = checked(&root).expect_err("a missing source");

    // Assert
    assert!(error.contains(BUILT), "{error}");
}

#[test]
fn a_note_written_inline_in_production_code_fails() {
    // Arrange
    let root = checkout();
    let inline = [
        (
            "crates/x/src/note.rs",
            "const A: &str = \"\\n[harness] x\";",
        ),
        (
            "apps/y/src/head.rs",
            "const A: &str = \"[application instructions\";",
        ),
    ];
    let allowed = [
        (
            "crates/x/src/note_test.rs",
            "const A: &str = \"[harness]\";",
        ),
        ("crates/x/src/x_test/a.rs", "const A: &str = \"[harness]\";"),
        ("crates/x/tests/note.rs", "const A: &str = \"[harness]\";"),
        ("crates/x/build.rs", "const A: &str = \"[harness]\";"),
        ("crates/x/src/note.txt", "[harness]"),
    ];
    for (source, text) in inline.iter().chain(&allowed) {
        write(&root, source, text);
    }

    // Act
    let error = checked(&root).expect_err("inline notes");

    // Assert
    let reported: Vec<&str> = error
        .lines()
        .filter_map(|line| line.split_once(": move the note"))
        .map(|(source, _)| source)
        .collect();
    assert_eq!(reported, ["apps/y/src/head.rs", "crates/x/src/note.rs"]);
}

#[test]
fn unreadable_inputs_fail() {
    // Arrange
    let invalid = checkout();
    write(&invalid, INVENTORY, "[[instruction]]\n");
    let missing = checkout();
    fs::remove_file(missing.path().join(INVENTORY)).expect("inventory");
    let binary = [
        "skills/a/SKILL.md",
        "crates/x/tests/b.rs",
        "crates/x/src/b.rs",
    ]
    .map(|source| {
        let root = checkout();
        write(&root, source, "");
        fs::write(root.path().join(source), [0xff]).expect("binary file");

        (source, root)
    });

    // Act
    let invalid = checked(&invalid).expect_err("an invalid inventory");
    let missing = checked(&missing).expect_err("no inventory");
    let no_git = check(Path::new("/missing/git"), checkout().path()).expect_err("no Git");

    // Assert
    assert!(invalid.starts_with(INVENTORY), "{invalid}");
    assert!(missing.contains("Failed to read"), "{missing}");
    assert!(no_git.contains("git ls-files"), "{no_git}");
    for (source, root) in binary {
        let error = checked(&root).expect_err(source);
        assert!(error.contains(source), "{error}");
    }
}

#[test]
fn discovery_finds_each_kind_of_instruction_and_skips_the_rest() {
    // Arrange
    let instructions = [
        "AGENTS.md",
        "apps/agentty/src/app/template/nested/more.md",
        "apps/agentty/src/app/template/title.txt",
        "crates/ag-harness/src/harness_test/builtin_definitions.json",
        "crates/ag-harness/src/harness_test/delegate_definition.json",
        "crates/ag-protocol/AGENTS.md",
        "crates/ag-session/src/agents/planner/agent.md",
        "skills/validate/SKILL.md",
    ];
    let others = [
        "README.md",
        "apps/ag-release/src/release/artifact_template/release_note.md.j2",
        "crates/ag-protocol/src/template",
        "crates/ag-protocol/template/outside_src.md",
        "crates/ag-session/src/agents/planner/notes.md",
        "skills/validate/references/more.md",
        ".hidden/AGENTS.md",
    ];

    // Act
    let found: Vec<&str> = instructions
        .iter()
        .chain(&others)
        .filter(|path| visible_parts(Path::new(path)).is_some_and(|parts| is_instruction(&parts)))
        .copied()
        .collect();

    // Assert
    assert_eq!(found, instructions);
    assert_eq!(visible_parts(Path::new("../AGENTS.md")), None);
}

#[cfg(unix)]
#[test]
fn a_linked_or_ignored_guide_needs_no_entry() {
    // Arrange
    let root = checkout();
    write(&root, ".gitignore", "ignored/\n");
    write(&root, "ignored/AGENTS.md", "text");
    write(&root, "docs/page.md", "text");
    std::os::unix::fs::symlink("page.md", root.path().join("docs/AGENTS.md")).expect("link");

    // Act
    let outcome = checked(&root);

    // Assert
    assert_eq!(outcome, Ok(2));
}
