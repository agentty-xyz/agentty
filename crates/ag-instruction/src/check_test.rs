//! Instruction reference, alias, and hook-name check unit tests.

#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::symlink_file as symlink;
use std::path::{Path, PathBuf};
use std::{fs, io};

use mockall::predicate::eq;
use tempfile::{TempDir, tempdir};

use crate::check::{InstructionCheck, check};
use crate::host::{Entry, MockHost};
use crate::policy::Policy;

struct Fixture {
    directory: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            directory: tempdir().expect("instruction fixture"),
        };
        fixture.write("AGENTS.md", "# Instructions\n");
        fixture.write(".pre-commit-config.yaml", "repos: []\n");
        fixture.aliases("");

        fixture
    }

    fn root(&self) -> &Path {
        self.directory.path()
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.root().join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("fixture directory");
        fs::write(path, text).expect("fixture file");
    }

    fn aliases(&self, directory: &str) {
        symlink("AGENTS.md", self.root().join(directory).join("CLAUDE.md"))
            .expect("instruction alias");
    }

    fn check(&self, documents: &[&str]) -> Result<usize, String> {
        self.check_with(documents, &policy())
    }

    fn check_with(&self, documents: &[&str], policy: &Policy) -> Result<usize, String> {
        let inventory: Vec<_> = documents.iter().map(PathBuf::from).collect();

        check(self.root(), &inventory, policy)
    }
}

fn policy() -> Policy {
    Policy {
        documents: vec![PathBuf::from("CONTRIBUTING.md")],
        files: ["CLAUDE.md", "AGENTS.md", ".pre-commit-config.yaml"]
            .map(str::to_owned)
            .to_vec(),
        hooks: ["check", "remote-check"].map(str::to_owned).into(),
        markdown_directories: vec![PathBuf::from("skills")],
        prefixes: ["crates/", "docs/", "skills/"].map(str::to_owned).to_vec(),
        second_root: None,
    }
}

#[test]
fn valid_paths_links_and_local_and_remote_hooks_pass() {
    // Arrange
    let fixture = Fixture::new();
    fixture.write("docs/guide.md", "# Guide\n");
    fixture.write("skills/example/references/usage notes.md", "# Notes\n");
    fixture.write("skills/example/SKILL.md", "# Example\n\
`docs/guide.md` and `docs/` and `.pre-commit-config.yaml`.\n\
[Notes](references/usage%20notes.md?view=1#details)\n\
[External](https://example.test/absent) [Remote](//example.test/path)\n\
[Email](mailto:contributor@example.test) [Section](#example) [Query](?view=1)\n\
`prek run check --all-files` and `prek run remote-check`\n\
```sh\nprek run check --all-files\nprek run --all-files\n```\n");

    // Act
    let result = fixture.check(&["AGENTS.md", "skills/example/SKILL.md"]);

    // Assert
    assert_eq!(result, Ok(2));
}

#[test]
fn markdown_destinations_with_titles_spaces_and_parentheses_are_checked() {
    // Arrange
    for (markdown, destination) in [
        (r#"[Guide](docs/guide.md "Guide")"#, "docs/guide.md"),
        ("[Guide](docs/guide.md 'Guide')", "docs/guide.md"),
        ("[Guide](docs/guide.md (Guide))", "docs/guide.md"),
        ("[Guide](<docs/guide file.md>)", "docs/guide file.md"),
        (
            r#"[Guide](<docs/guide file.md> "Guide")"#,
            "docs/guide file.md",
        ),
        ("[Guide](docs/guide(part(1)).md)", "docs/guide(part(1)).md"),
        (r"[Guide](docs/guide\(part\).md)", "docs/guide(part).md"),
        (
            "[Guide][usage]\n\n[usage]: <docs/guide file.md> 'Guide'",
            "docs/guide file.md",
        ),
        (
            r#"![Guide](<docs/guide file.md> "Guide")"#,
            "docs/guide file.md",
        ),
        ("[Guide](\n docs/guide.md\n \"Guide\"\n)", "docs/guide.md"),
    ] {
        let fixture = Fixture::new();
        fixture.write(destination, "# Guide\n");
        fixture.write("AGENTS.md", &format!("# Instructions\n\n{markdown}\n"));

        // Act
        let valid = fixture.check(&["AGENTS.md"]);
        fs::remove_file(fixture.root().join(destination)).expect("remove link target");
        let missing = fixture.check(&["AGENTS.md"]);

        // Assert
        assert_eq!(valid, Ok(1), "{markdown}");
        assert!(
            missing
                .expect_err(markdown)
                .starts_with("AGENTS.md:3: invalid local link "),
            "{markdown}"
        );
    }
}

#[test]
fn external_links_and_literal_markdown_examples_are_not_local_targets() {
    // Arrange
    let fixture = Fixture::new();
    fixture.write(
        "AGENTS.md",
        "# Instructions\n\n[External](https://example.test/absent \
         \"External\")\n[Remote](<//example.test/absent path> \
         'Remote')\n[Email](mailto:author@example.test \"Email\") [Anchor](#instructions \
         \"Anchor\")\n\n`[Example](docs/missing-inline.md)`\n\n```md\n[Example](docs/\
         missing-fenced.md)\n```\n",
    );

    // Act
    let result = fixture.check(&["AGENTS.md"]);

    // Assert
    assert_eq!(result, Ok(1));
}

#[test]
fn missing_references_are_aggregated_with_source_lines() {
    // Arrange
    let fixture = Fixture::new();
    fixture.write(
        "AGENTS.md",
        "# Instructions\n\nRead `docs/removed.md`.\n```sh\nprek run removed-check \
         --all-files\n```\n",
    );
    fixture.write("CONTRIBUTING.md", "[Architecture](docs/removed.md)\n");

    // Act
    let result = fixture.check(&["CONTRIBUTING.md", "AGENTS.md"]);

    // Assert
    assert_eq!(
        result,
        Err(
            "AGENTS.md:3: missing path docs/removed.md\nAGENTS.md:5: unknown hook \
             removed-check\nCONTRIBUTING.md:1: invalid local link docs/removed.md"
                .to_owned()
        )
    );
}

#[test]
fn placeholders_identifiers_and_multiple_backticks_are_ignored() {
    // Arrange
    let fixture = Fixture::new();
    fixture.write(
        "AGENTS.md",
        "# Instructions\n`crates/<name>/src/lib.rs` `crates/example/{module}.rs` \
         `crates/*/Cargo.toml` \
         `apps/<name>/src/main.rs`\n`crates/ag-store/migrations/NNN_description.sql` \
         `std::fs::read()` `linux/arm64`\n``docs/not-a-reference.md``\n",
    );

    // Act
    let result = fixture.check(&["AGENTS.md"]);

    // Assert
    assert_eq!(result, Ok(1));
}

#[test]
fn guides_reject_parent_relative_paths_that_other_instructions_may_use() {
    // Arrange
    let fixture = Fixture::new();
    fixture.write("docs/guide.md", "# Guide\n");
    fixture.write(
        "crates/example/AGENTS.md",
        "# Example\n`../../docs/guide.md`\n[Guide](../../docs/guide.md#usage)\n`..` `range/a..b`\n",
    );
    fixture.aliases("crates/example");
    fixture.write("skills/example/SKILL.md", "[Guide](../../docs/guide.md)\n");

    // Act
    let result = fixture.check(&[
        "AGENTS.md",
        "crates/example/AGENTS.md",
        "skills/example/SKILL.md",
    ]);

    // Assert
    assert_eq!(
        result,
        Err(
            "crates/example/AGENTS.md:2: parent-relative path ../../docs/guide.md; write it from \
             the repository root\ncrates/example/AGENTS.md:3: parent-relative path \
             ../../docs/guide.md#usage; write it from the repository root"
                .to_owned()
        )
    );
}

#[test]
fn local_links_cannot_escape_through_parent_components_or_symlinks() {
    // Arrange
    let fixture = Fixture::new();
    fixture.write(
        "skills/example/SKILL.md",
        "[Outside](../../AGENTS.md)\n[Alias](alias.md)\n",
    );
    symlink(
        fixture.root().join("AGENTS.md"),
        fixture.root().join("skills/example/alias.md"),
    )
    .expect("escaping alias");
    let mut host = MockHost::new();
    host.expect_canonicalize()
        .returning(|path| fs::canonicalize(path));
    let policy = policy();
    let check = InstructionCheck::new(&host, &policy).expect("patterns");
    let root = fs::canonicalize(fixture.root().join("skills")).expect("nested root");
    let text = fs::read_to_string(root.join("example/SKILL.md")).expect("nested guide");
    let mut errors = Vec::new();

    // Act
    check
        .check_text(&root, Path::new("example/SKILL.md"), &text, &mut errors)
        .expect("read links");

    // Assert
    assert_eq!(errors.len(), 2);
    assert!(
        errors
            .iter()
            .all(|error| error.contains("invalid local link"))
    );
}

#[test]
fn missing_copied_and_wrong_aliases_fail_in_their_own_directory() {
    // Arrange
    for alias_kind in [
        None,
        Some(Entry::File),
        Some(Entry::Symlink(PathBuf::from("README.md"))),
    ] {
        let mut host = MockHost::new();
        host.expect_inspect()
            .with(eq(Path::new("repo/skills/example/CLAUDE.md")))
            .once()
            .return_once(|_| Ok(alias_kind));
        let policy = policy();
        let check = InstructionCheck::new(&host, &policy).expect("patterns");
        let mut errors = Vec::new();

        // Act
        check
            .check_aliases(
                Path::new("repo"),
                Path::new("skills/example/AGENTS.md"),
                &mut errors,
            )
            .expect("inspect aliases");

        // Assert
        assert_eq!(
            errors,
            ["skills/example/CLAUDE.md: must be a symlink to AGENTS.md"]
        );
    }
}

#[test]
fn inventory_deduplicates_and_keeps_untracked_guides_but_skips_aliases_and_deletions() {
    // Arrange
    let fixture = Fixture::new();
    fixture.write("skills/new/SKILL.md", "# New skill\n");
    fixture.write("skills/new/references/details.md", "# Details\n");
    symlink("SKILL.md", fixture.root().join("skills/new/CLAUDE.md")).expect("skill alias");
    fixture.write("crates/example/AGENTS.md", "# Local\n");
    fixture.aliases("crates/example");
    fixture.write("src/unrelated.md", "# Unrelated\n");
    let inventory = [
        "AGENTS.md",
        "AGENTS.md",
        "CLAUDE.md",
        "skills/new/SKILL.md",
        "skills/new/references/details.md",
        "skills/new/CLAUDE.md",
        "crates/example/AGENTS.md",
        "skills/deleted/SKILL.md",
        "src/unrelated.md",
        "skills/not-markdown.rs",
    ];

    // Act
    let result = fixture.check(&inventory);

    // Assert
    assert_eq!(result, Ok(4));
}

#[test]
fn missing_root_guide_cannot_pass_as_an_empty_inventory() {
    // Arrange
    let fixture = Fixture::new();
    fs::remove_file(fixture.root().join("AGENTS.md")).expect("remove root guide");

    // Act
    let result = fixture.check(&["AGENTS.md"]);

    // Assert
    assert_eq!(
        result,
        Err("AGENTS.md: missing root instruction guide".to_owned())
    );
}

#[test]
fn metadata_and_reference_permission_failures_are_observable() {
    // Arrange
    let mut host = MockHost::new();
    host.expect_inspect()
        .returning(|_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")));
    host.expect_canonicalize()
        .returning(|_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")));
    let policy = policy();
    let check = InstructionCheck::new(&host, &policy).expect("patterns");

    // Act
    let inspected = check.inspect(Path::new("repo/AGENTS.md"));
    let resolved = check.resolve(Path::new("repo/docs/guide.md"));

    // Assert
    assert_eq!(
        inspected,
        Err("Failed to inspect repo/AGENTS.md: denied".to_owned())
    );
    assert_eq!(
        resolved,
        Err("Failed to resolve repo/docs/guide.md: denied".to_owned())
    );
}

#[test]
fn invalid_regex_is_an_error() {
    // Arrange / Act
    let result = InstructionCheck::pattern("[");

    // Assert
    assert!(
        result
            .expect_err("invalid pattern")
            .starts_with("Invalid instruction pattern:")
    );
}

#[test]
fn markdown_outside_guides_and_skills_is_checked_when_the_caller_names_it() {
    // Arrange
    let fixture = Fixture::new();
    fixture.write("docs/guide.md", "# Guide\n");
    fixture.write("handbook/setup.md", "`docs/guide.md` `docs/removed.md`\n");
    fixture.write("CONTRIBUTING.md", "[Setup](handbook/setup.md)\n");
    let inventory = ["AGENTS.md", "CONTRIBUTING.md", "handbook/setup.md"];
    let listed = Policy {
        documents: vec![PathBuf::from("handbook/setup.md")],
        ..policy()
    };
    let directory = Policy {
        markdown_directories: vec![PathBuf::from("handbook")],
        ..policy()
    };

    // Act
    let by_name = fixture.check_with(&inventory, &listed);
    let by_directory = fixture.check_with(&inventory, &directory);
    let ignored = fixture.check_with(&inventory, &Policy::default());

    // Assert
    let finding = "handbook/setup.md:1: missing path docs/removed.md".to_owned();
    assert_eq!(by_name, Err(finding.clone()));
    assert_eq!(by_directory, Err(finding));
    assert_eq!(ignored, Ok(1));
}

#[test]
fn paths_resolve_against_the_second_root_the_caller_names() {
    // Arrange
    let fixture = Fixture::new();
    let companion = tempdir().expect("companion checkout");
    fs::create_dir_all(companion.path().join("crates/shared")).expect("companion directory");
    fixture.write(
        "AGENTS.md",
        "# Instructions\n`crates/shared` `crates/absent`\n[Shared](crates/shared)\n",
    );
    let with_second_root = Policy {
        second_root: Some(companion.path().to_owned()),
        ..policy()
    };

    // Act
    let without = fixture.check(&["AGENTS.md"]);
    let with = fixture.check_with(&["AGENTS.md"], &with_second_root);

    // Assert
    assert_eq!(
        without,
        Err(
            "AGENTS.md:2: missing path crates/shared\nAGENTS.md:2: missing path \
             crates/absent\nAGENTS.md:3: invalid local link crates/shared"
                .to_owned()
        )
    );
    assert_eq!(
        with,
        Err(
            "AGENTS.md:2: missing path crates/absent\nAGENTS.md:3: invalid local link \
             crates/shared"
                .to_owned()
        )
    );
}

#[test]
fn unreadable_documents_and_roots_do_not_become_empty_successes() {
    // Arrange
    let policy = policy();
    let inventory = [PathBuf::from("AGENTS.md")];
    for fail_read in [true, false] {
        let mut host = MockHost::new();
        host.expect_read()
            .returning(|_| Err(io::Error::other("read failed")));
        host.expect_inspect().returning(|_| Ok(Some(Entry::File)));
        host.expect_canonicalize().returning(move |path| {
            if fail_read {
                Ok(path.to_owned())
            } else {
                Err(io::Error::other("root unreadable"))
            }
        });
        let check = InstructionCheck::new(&host, &policy).expect("patterns");

        // Act
        let result = check.run(Path::new("repo"), &inventory);

        // Assert
        let message = if fail_read {
            "Failed to read repo/AGENTS.md: read failed"
        } else {
            "Failed to resolve repository root: root unreadable"
        };
        assert_eq!(result, Err(message.to_owned()));
    }
}
