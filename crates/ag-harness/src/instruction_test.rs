//! Instruction-file unit tests for file selection, containment, limits, and
//! the result key that marks folder files as shown.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};

use super::{
    FolderInstructions, InstructionFiles, MAX_INSTRUCTION_BYTES, TRUNCATION_NOTE, attach,
    folder_instructions, shown_folders,
};
use crate::file_system::LocalFileSystem;
use crate::model::ModelMessage;

#[test]
fn global_returns_the_configured_file() {
    // Arrange
    let files = InstructionFiles::default().with_global("/home/user/.agentty/AGENTS.md");

    // Act
    let global = files.global();

    // Assert
    assert_eq!(global, Some(Path::new("/home/user/.agentty/AGENTS.md")));
    assert_eq!(InstructionFiles::default().global(), None);
}

#[tokio::test]
async fn startup_prompt_without_startup_files_is_only_its_heading_in_a_repository() {
    // Arrange
    let (_directory, root) = repository(&[("src/AGENTS.md", "Nested only")]);
    let files = InstructionFiles::default().with_global(root.join("missing/AGENTS.md"));

    // Act
    let repository_prompt = files.startup_prompt(&LocalFileSystem, Some(&root)).await;
    let bare_prompt = files.startup_prompt(&LocalFileSystem, None).await;

    // Assert
    let repository_prompt = repository_prompt.expect("a repository should get the heading");
    assert!(repository_prompt.starts_with("# Instruction files\n\n"));
    assert!(repository_prompt.contains("`instruction_files`"));
    assert!(!repository_prompt.contains("## "));
    assert_eq!(bare_prompt, None);
}

#[tokio::test]
async fn startup_prompt_holds_the_global_file_without_a_repository() {
    // Arrange
    let (_directory, root) = repository(&[("AGENTS.md", "Global rule")]);
    let files = InstructionFiles::default().with_global(root.join("AGENTS.md"));

    // Act
    let prompt = files.startup_prompt(&LocalFileSystem, None).await;

    // Assert
    let prompt = prompt.expect("the global file should be read");
    assert!(prompt.ends_with("\n\n## Global instructions\n\nGlobal rule"));
    assert!(!prompt.contains("## `AGENTS.md`"));
}

#[tokio::test]
async fn startup_prompt_skips_a_global_path_naming_no_file() {
    // Arrange
    let files = InstructionFiles::default().with_global("/");

    // Act
    let prompt = files.startup_prompt(&LocalFileSystem, None).await;

    // Assert
    assert_eq!(prompt, None);
}

#[tokio::test]
async fn root_agents_symlink_within_the_repository_is_read_at_its_target() {
    // Arrange
    let (_directory, root) = repository(&[("CLAUDE.md", "Shared rule")]);
    symlink(root.join("CLAUDE.md"), root.join("AGENTS.md")).expect("agents symlink");

    // Act
    let prompt = InstructionFiles::default()
        .startup_prompt(&LocalFileSystem, Some(&root))
        .await;

    // Assert
    let prompt = prompt.expect("the linked file should be read");
    assert!(prompt.ends_with("\n\n## `AGENTS.md`\n\nShared rule"));
}

#[tokio::test]
async fn root_agents_file_outside_the_repository_or_unreadable_falls_back_to_claude() {
    // Arrange
    let (_outside_directory, outside) = repository(&[("AGENTS.md", "Outside rule")]);
    let (_linked_directory, linked) = repository(&[("CLAUDE.md", "Linked fallback")]);
    symlink(outside.join("AGENTS.md"), linked.join("AGENTS.md")).expect("outside symlink");
    let (_folder_directory, folder) = repository(&[
        ("AGENTS.md/placeholder", ""),
        ("CLAUDE.md", "Folder fallback"),
    ]);
    let files = InstructionFiles::default();

    // Act
    let linked_prompt = files.startup_prompt(&LocalFileSystem, Some(&linked)).await;
    let folder_prompt = files.startup_prompt(&LocalFileSystem, Some(&folder)).await;

    // Assert
    let linked_prompt = linked_prompt.expect("the fallback should be read");
    assert!(linked_prompt.ends_with("\n\n## `CLAUDE.md`\n\nLinked fallback"));
    assert!(!linked_prompt.contains("Outside rule"));
    let folder_prompt = folder_prompt.expect("the fallback should be read");
    assert!(folder_prompt.ends_with("\n\n## `CLAUDE.md`\n\nFolder fallback"));
}

#[tokio::test]
async fn startup_files_together_are_cut_to_the_limit() {
    // Arrange
    let global_rule = "g".repeat(MAX_INSTRUCTION_BYTES);
    let root_rule = "é".repeat(MAX_INSTRUCTION_BYTES);
    let (_directory, root) = repository(&[
        ("global.md", global_rule.as_str()),
        ("AGENTS.md", root_rule.as_str()),
    ]);
    let files = InstructionFiles::default().with_global(root.join("global.md"));

    // Act
    let prompt = files.startup_prompt(&LocalFileSystem, Some(&root)).await;

    // Assert
    let prompt = prompt.expect("startup files should be read");
    let sections = &prompt[prompt.find("\n\n## ").expect("first section")..];
    assert!(sections.len() <= MAX_INSTRUCTION_BYTES);
    assert!(sections.ends_with(TRUNCATION_NOTE));
    assert!(!sections.contains("`AGENTS.md`"));
}

#[tokio::test]
async fn folder_instructions_list_unshown_folder_files_outermost_first() {
    // Arrange
    let long_rule = "r".repeat(MAX_INSTRUCTION_BYTES + 1);
    let (_directory, root) = repository(&[
        ("AGENTS.md", "Root rule"),
        ("a/AGENTS.md", "A rule"),
        ("a/b/CLAUDE.md", long_rule.as_str()),
        ("a/b/c/AGENTS.md", "C rule"),
    ]);
    let shown = HashSet::from(["a/b/c".to_string()]);

    // Act
    let files = folder_instructions(&LocalFileSystem, &root, "a/b/c/file.rs", &shown).await;

    // Assert
    assert_eq!(files.len(), 2);
    assert_eq!(files[0], folder_file("A rule", "a/AGENTS.md"));
    assert_eq!(files[1].path, "a/b/CLAUDE.md");
    assert_eq!(files[1].content.len(), MAX_INSTRUCTION_BYTES);
    assert!(files[1].content.ends_with(TRUNCATION_NOTE));
}

#[tokio::test]
async fn folder_instructions_ignore_root_and_unplain_paths() {
    // Arrange
    let (_directory, root) = repository(&[("AGENTS.md", "Root rule"), ("a/AGENTS.md", "A rule")]);
    let shown = HashSet::new();

    // Act
    let empty = folder_instructions(&LocalFileSystem, &root, "", &shown).await;
    let root_file = folder_instructions(&LocalFileSystem, &root, "Cargo.toml", &shown).await;
    let parent = folder_instructions(&LocalFileSystem, &root, "../a/file.rs", &shown).await;
    let current = folder_instructions(&LocalFileSystem, &root, "./a/file.rs", &shown).await;

    // Assert
    assert_eq!(empty, []);
    assert_eq!(root_file, []);
    assert_eq!(parent, []);
    assert_eq!(current, []);
}

#[test]
fn shown_folders_read_only_the_result_key_of_json_results() {
    // Arrange
    let attached = attach(
        r#"{"path":"a/b/file.rs"}"#,
        &[folder_file("B rule", "a/b/AGENTS.md")],
    )
    .expect("object result");
    let messages = [
        ModelMessage::User("instruction_files a/AGENTS.md".to_string()),
        tool_result(r#"{"path":"c/file.rs"}"#),
        tool_result("instruction_files is not JSON"),
        tool_result(r#"{"content":"\"instruction_files\":[{\"path\":\"d/AGENTS.md\"}]"}"#),
        tool_result(&attached),
    ];

    // Act
    let shown = shown_folders(&messages);

    // Assert
    assert_eq!(shown, HashSet::from(["a/b".to_string()]));
}

#[test]
fn attach_adds_the_files_as_the_last_key_of_an_object() {
    // Arrange
    let files = [folder_file("A rule", "a/AGENTS.md")];

    // Act
    let attached = attach(r#"{"path":"a/file.rs"}"#, &files);
    let rejected = attach("not an object", &files);

    // Assert
    assert_eq!(
        attached.as_deref(),
        Some(
            r#"{"path":"a/file.rs","instruction_files":[{"content":"A rule","path":"a/AGENTS.md"}]}"#
        )
    );
    assert_eq!(rejected, None);
}

/// Returns a temporary folder holding `files`, with its canonical path.
fn repository(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let directory = tempdir().expect("temporary directory");
    let root = directory
        .path()
        .canonicalize()
        .expect("canonical temporary directory");
    for (path, content) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap_or(&root)).expect("parent folder");
        fs::write(path, content).expect("file");
    }

    (directory, root)
}

fn folder_file(content: &str, path: &str) -> FolderInstructions {
    FolderInstructions {
        content: content.to_string(),
        path: path.to_string(),
    }
}

fn tool_result(content: &str) -> ModelMessage {
    ModelMessage::ToolResult {
        call_id: "call".to_string(),
        content: content.to_string(),
        name: "read".to_string(),
    }
}
