//! Reading a range of commits against real throwaway repositories, each
//! rule with the forgery it stops: a commit-graph or `shallow` file that
//! hides a commit, an object swapped for another, oversized ranges and
//! commits, headers Git does not write, and a file named like the range.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha1::{Digest, Sha1};
use tempfile::{TempDir, tempdir};

use super::{
    CommitIdentity, CommitMessage, CommitRange, CommitReach, MAX_COMMIT_BYTES, MAX_RANGE_COMMITS,
    commit_reaches, hex, history_read, judge_range, parse_commit_batch, parse_commit_sizes,
    read_commit_range,
};
use crate::GitError;

/// A repository with one commit, the base.
struct Repository {
    base: String,
    path: PathBuf,
    _directory: TempDir,
}

impl Repository {
    fn new() -> Self {
        Self::with_object_format("sha1")
    }

    fn with_object_format(format: &str) -> Self {
        let directory = tempdir().expect("directory");
        let path = directory.path().join("repository");
        std::fs::create_dir_all(&path).expect("repository");
        git(
            &path,
            &[
                "init",
                "-q",
                "-b",
                "main",
                &format!("--object-format={format}"),
            ],
        );
        git(&path, &["config", "user.name", "Test"]);
        git(&path, &["config", "user.email", "test@example.com"]);
        git(&path, &["config", "commit.gpgsign", "false"]);
        let mut repository = Self {
            base: String::new(),
            path,
            _directory: directory,
        };
        repository.base = repository.commit("Base");

        repository
    }

    /// Commits with `message` and returns the commit.
    fn commit(&self, message: &str) -> String {
        git(
            &self.path,
            &["commit", "-q", "--allow-empty", "-m", message],
        );

        output(&self.path, &["rev-parse", "HEAD"])
    }

    /// Writes a raw commit above `parents` with `extra` headers after its
    /// committer and `message`, as an agent could, and returns it.
    fn raw(&self, parents: &[&str], extra: &str, message: &[u8]) -> String {
        let tree = output(&self.path, &["rev-parse", "HEAD^{tree}"]);
        let parents = parents.iter().fold(String::new(), |mut lines, parent| {
            lines.push_str("parent ");
            lines.push_str(parent);
            lines.push('\n');
            lines
        });
        let mut object = format!(
            "tree {tree}\n{parents}author A <a@example.com> 1 +0000\ncommitter A <a@example.com> \
             1 +0000\n{extra}\n"
        )
        .into_bytes();
        object.extend_from_slice(message);

        self.write_commit(&object)
    }

    /// Writes `object` as a commit with Git's checks off.
    fn write_commit(&self, object: &[u8]) -> String {
        let mut child = Command::new("git")
            .args([
                "hash-object",
                "-t",
                "commit",
                "-w",
                "--literally",
                "--stdin",
            ])
            .current_dir(&self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("git runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(object)
            .expect("object written");
        let written = child.wait_with_output().expect("git ends");

        String::from_utf8_lossy(&written.stdout).trim().to_string()
    }

    async fn read(&self, head: &str) -> Result<CommitRange, GitError> {
        read_commit_range(self.path.clone(), self.base.clone(), head.to_string()).await
    }
}

fn git(repo: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()
        .expect("git runs");
    assert!(
        status.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

fn output(repo: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()
        .expect("git runs");

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The messages of a range's commits, `None` for a range not read.
fn messages_of(range: &CommitRange) -> Option<Vec<CommitMessage>> {
    match range {
        CommitRange::Commits(commits) => Some(
            commits
                .iter()
                .map(|commit| commit.message.clone())
                .collect(),
        ),
        CommitRange::TooManyCommits
        | CommitRange::CommitTooLarge
        | CommitRange::ReachesBelowBase => None,
    }
}

fn texts(range: CommitRange) -> Vec<String> {
    match range {
        CommitRange::Commits(commits) => commits
            .into_iter()
            .map(|commit| match commit.message {
                CommitMessage::Text(text) => text,
                CommitMessage::Opaque => "opaque".to_string(),
            })
            .collect(),
        other => vec![format!("{other:?}")],
    }
}

#[tokio::test]
async fn a_range_reads_each_commit_once_across_merges_and_unrelated_roots() {
    // Arrange: above the base, a commit, a side commit, an unrelated root,
    // and an octopus merge of the three.
    let repository = Repository::new();
    let first = repository.commit("First");
    let side = repository.raw(&[&repository.base], "", b"Side");
    let root = repository.raw(&[], "", b"Root");
    let merge = repository.raw(&[&first, &side, &root], "", b"Merge");

    // Act
    let range = repository.read(&merge).await.expect("range read");

    // Assert
    let mut read = texts(range);
    read.sort();
    assert_eq!(read, ["First\n", "Merge", "Root", "Side"]);
}

#[tokio::test]
async fn a_commit_a_forge_could_show_otherwise_is_opaque_and_an_empty_one_is_text() {
    // Arrange: one commit per rule, each above the last.
    let repository = Repository::new();
    let signature = "gpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n";
    let sha256_signature =
        "gpgsig-sha256 -----BEGIN SSH SIGNATURE-----\n U1NIU0lH\n -----END SSH SIGNATURE-----\n";
    let two_signatures = format!("{signature}{sha256_signature}");
    let cases: [(&str, &[u8], bool); 13] = [
        ("", b"Plain", true),
        (signature, b"Signed", true),
        (sha256_signature, b"Signed in SHA-256", true),
        ("", b"", true),
        ("encoding ISO-8859-1\n", b"Named encoding", false),
        ("note @alice closes #12\n", b"Unknown header", false),
        ("mergetag object 1\n", b"Merge tag", false),
        (&two_signatures, b"Two signatures", false),
        (
            "gpgsig -----BEGIN PGP SIGNATURE-----\n Thanks @alice, closes #12\n -----END PGP \
             SIGNATURE-----\n",
            b"Text in a signature",
            false,
        ),
        (
            "gpgsig -----BEGIN PGP SIGNATURE-----\n abc\n -----END SSH SIGNATURE-----\n",
            b"Signature of two kinds",
            false,
        ),
        (
            "committer B <b@example.com> 1 +0000\n",
            b"Second committer",
            false,
        ),
        ("", b"Clean subject\n\nbody\0 hidden @alice", false),
        ("", b"Ping @\xffalice", false),
    ];
    let mut parent = repository.base.clone();
    for (extra, message, _) in &cases {
        parent = repository.raw(&[&parent], extra, message);
    }

    // Act
    let range = repository.read(&parent).await.expect("range read");

    // Assert
    let text = |message: &[u8]| CommitMessage::Text(String::from_utf8_lossy(message).into_owned());
    assert_eq!(
        messages_of(&range),
        Some(
            cases
                .map(|(_, message, plain)| if plain {
                    text(message)
                } else {
                    CommitMessage::Opaque
                })
                .to_vec()
        )
    );
}

#[tokio::test]
async fn a_header_out_of_place_or_an_encoding_git_wrote_is_opaque() {
    // Arrange: a commit Git itself stored in UTF-16 with an `encoding`
    // header, and above it one whose committer comes before its author.
    let repository = Repository::new();
    git(
        &repository.path,
        &[
            "-c",
            "i18n.commitEncoding=UTF-16LE",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Fix it for @alice, closes #12",
        ],
    );
    let encoded = output(&repository.path, &["rev-parse", "HEAD"]);
    let tree = output(&repository.path, &["rev-parse", "HEAD^{tree}"]);
    let head = repository.write_commit(
        format!(
            "tree {tree}\nparent {encoded}\ncommitter A <a@example.com> 1 +0000\nauthor A \
             <a@example.com> 1 +0000\n\nOut of place"
        )
        .as_bytes(),
    );

    // Act
    let range = repository.read(&head).await.expect("range read");

    // Assert
    assert_eq!(
        messages_of(&range),
        Some(vec![CommitMessage::Opaque, CommitMessage::Opaque])
    );
}

#[tokio::test]
async fn a_host_commit_names_no_encoding_whatever_the_repository_configures() {
    // Arrange
    let repository = Repository::new();
    git(
        &repository.path,
        &["config", "i18n.commitEncoding", "UTF-16LE"],
    );
    crate::repo::run_git_command_sync(
        &repository.path,
        &["commit", "-q", "--allow-empty", "-m", "Add the api"],
        "commit",
    )
    .expect("host commit");
    let head = output(&repository.path, &["rev-parse", "HEAD"]);

    // Act
    let range = repository.read(&head).await.expect("range read");

    // Assert
    assert_eq!(texts(range), ["Add the api\n"]);
}

#[tokio::test]
async fn a_forged_commit_graph_cannot_hide_a_commit_below_the_head() {
    // Arrange: base ← unclean ← middle ← head, and a commit-graph file that
    // says the middle commit's parent is the base.
    let repository = Repository::new();
    let unclean = repository.commit("Thanks @alice, closes #12");
    let middle = repository.commit("Add the api");
    let head = repository.commit("Test the api");
    git(&repository.path, &["commit-graph", "write", "--reachable"]);
    forge_graph_parent(
        &repository.path.join(".git/objects/info/commit-graph"),
        &middle,
        &repository.base,
    );

    // Act
    let range = repository.read(&head).await.expect("range read");

    // Assert
    assert_eq!(
        texts(range),
        [
            "Thanks @alice, closes #12\n",
            "Add the api\n",
            "Test the api\n"
        ],
        "{unclean} was hidden"
    );
}

#[tokio::test]
async fn a_shallow_boundary_that_hides_a_commit_reaches_below_the_base() {
    // Arrange: `shallow` names the middle commit, so the walk stops there
    // and never lists the unclean commit below it.
    let repository = Repository::new();
    repository.commit("Thanks @alice, closes #12");
    let middle = repository.commit("Add the api");
    let head = repository.commit("Test the api");
    std::fs::write(repository.path.join(".git/shallow"), format!("{middle}\n")).expect("shallow");

    // Act
    let range = repository.read(&head).await.expect("range read");

    // Assert
    assert_eq!(range, CommitRange::ReachesBelowBase);
}

#[tokio::test]
async fn an_object_swapped_for_another_commit_fails_the_read() {
    // Arrange: the unclean commit's loose file holds a clean commit's bytes.
    let repository = Repository::new();
    let unclean = repository.commit("Hello @alice closes #12");
    let head = repository.commit("Clean subject");
    let tree = output(&repository.path, &["rev-parse", "HEAD^{tree}"]);
    let clean = repository.write_commit(
        format!(
            "tree {tree}\nparent {}\nauthor A <a@example.com> 1 +0000\ncommitter A \
             <a@example.com> 1 +0000\n\nClean looking text\n",
            repository.base
        )
        .as_bytes(),
    );
    let objects = repository.path.join(".git/objects");
    let loose = |id: &str| objects.join(&id[..2]).join(&id[2..]);
    std::fs::remove_file(loose(&unclean)).expect("unclean object removed");
    std::fs::copy(loose(&clean), loose(&unclean)).expect("object swapped");

    // Act
    let range = repository.read(&head).await;

    // Assert
    assert!(
        matches!(&range, Err(GitError::OutputParse(message)) if message.contains("does not hash")),
        "{range:?}"
    );
}

#[tokio::test]
async fn a_range_too_long_or_a_commit_too_large_is_not_read() {
    // Arrange: one commit past the bound, imported in one process, and a
    // commit larger than the bound.
    let repository = Repository::new();
    let mut stream = String::new();
    for index in 0..=MAX_RANGE_COMMITS {
        let from = if index == 0 {
            format!("from {}\n", repository.base)
        } else {
            String::new()
        };
        stream.push_str("commit refs/heads/many\ncommitter A <a@example.com> 1 +0000\ndata 1\nx\n");
        stream.push_str(&from);
        stream.push('\n');
    }
    let mut import = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&repository.path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("git runs");
    import
        .stdin
        .take()
        .expect("stdin")
        .write_all(stream.as_bytes())
        .expect("stream written");
    assert!(import.wait().expect("import ends").success());
    let many = output(&repository.path, &["rev-parse", "many"]);
    let large = repository.raw(&[&repository.base], "", &vec![b'x'; MAX_COMMIT_BYTES]);

    // Act
    let too_many = repository.read(&many).await.expect("range read");
    let too_large = repository.read(&large).await.expect("range read");

    // Assert
    assert_eq!(too_many, CommitRange::TooManyCommits);
    assert_eq!(too_large, CommitRange::CommitTooLarge);
}

#[tokio::test]
async fn a_file_named_like_the_range_cannot_make_it_ambiguous() {
    // Arrange: an untracked file the repository ignores, named for the range.
    let repository = Repository::new();
    let head = repository.commit("Add the api");
    std::fs::write(
        repository.path.join(format!("{}..{head}", repository.base)),
        "range",
    )
    .expect("file");
    std::fs::write(repository.path.join(".git/info/exclude"), "*..*\n").expect("exclude");

    // Act
    let range = repository.read(&head).await.expect("range read");

    // Assert
    assert_eq!(texts(range), ["Add the api\n"]);
}

#[tokio::test]
async fn a_repository_of_sha256_ids_reads_and_verifies_its_commits() {
    // Arrange
    let repository = Repository::with_object_format("sha256");
    let head = repository.commit("Add the api");

    // Act
    let range = repository.read(&head).await.expect("range read");

    // Assert
    assert_eq!(texts(range), ["Add the api\n"]);
}

#[tokio::test]
async fn an_empty_range_reads_nothing_and_a_name_is_refused() {
    // Arrange
    let repository = Repository::new();

    // Act
    let empty = repository.read(&repository.base).await;
    let named = read_commit_range(
        repository.path.clone(),
        "main".to_string(),
        repository.base.clone(),
    )
    .await;

    // Assert
    assert_eq!(empty.expect("range read"), CommitRange::Commits(Vec::new()));
    assert!(named.is_err());
}

#[test]
fn a_head_missing_from_the_range_reaches_below_the_base() {
    // Arrange: a read commit, but not the head.
    let objects = [(
        "1".repeat(40),
        b"tree t\nauthor A\ncommitter A\n\nListed".to_vec(),
    )];

    // Act
    let judged = judge_range(&objects, ("b", "h"));

    // Assert
    assert_eq!(judged, CommitRange::ReachesBelowBase);
}

#[test]
fn headers_are_git_s_only_with_a_tree_first_and_an_author_then_a_committer() {
    // Arrange
    let cases: [(&[u8], bool); 8] = [
        (b"tree t\nparent p\nauthor A\ncommitter A", true),
        (b"tree t\nauthor A\r\ncommitter A", false),
        (b"tree t\nauthor A\0\ncommitter A", false),
        (
            b"tree t\nauthor A\ncommitter A\ngpgsig -----BEGIN PGP SIGNATURE-----",
            false,
        ),
        (b"parent p\ntree t\nauthor A\ncommitter A", false),
        (b"tree t\ncommitter A\nauthor A", false),
        (b"tree t\nauthor A", false),
        (
            b"tree t\nauthor A\ncommitter A\ngpgsig s\n more\nnote",
            false,
        ),
    ];

    for (headers, git_s) in cases {
        // Act
        let judged = super::headers_as_git_writes(headers);

        // Assert
        assert_eq!(judged, git_s, "{}", String::from_utf8_lossy(headers));
    }
}

#[test]
fn a_batch_answer_is_read_only_when_it_holds_each_commit_once_in_order() {
    // Arrange
    let first = "1".repeat(40);
    let second = "2".repeat(40);
    let commits = [first.as_str(), second.as_str()];
    let object = |id: &str| format!("{id} commit 9\ntree x\n\nA\n");
    let whole = format!("{}{}", object(&first), object(&second));
    let cases = [
        (whole.clone(), true),
        (object(&first), false),
        (format!("{whole}extra"), false),
        (format!("{}{}", object(&second), object(&first)), false),
        (whole.replacen("commit 9", "blob 9", 1), false),
        (whole.replacen("commit 9", "commit nine", 1), false),
        (whole.replacen("commit 9", "commit 99", 1), false),
        (whole.replacen('\n', "", 1), false),
        (format!("{first} commit 9"), false),
        (format!("{first} commit {}\n", usize::MAX), false),
    ];

    for (index, (batch, read)) in cases.iter().enumerate() {
        // Act
        let parsed = parse_commit_batch(batch.as_bytes(), &commits);

        // Assert
        assert_eq!(parsed.is_ok(), *read, "case {index}");
    }
    assert!(parse_commit_batch(b"\xff commit 1\nA\n", &commits[..1]).is_err());
    let oversized = format!(
        "{first} commit {}\n{}\n",
        MAX_COMMIT_BYTES + 1,
        "x".repeat(MAX_COMMIT_BYTES + 1)
    );
    assert!(
        parse_commit_batch(oversized.as_bytes(), &commits[..1]).is_err(),
        "an object past the bound"
    );
}

#[test]
fn a_size_answer_is_read_only_when_it_names_each_commit_once_in_order() {
    // Arrange
    let first = "1".repeat(40);
    let second = "2".repeat(40);
    let commits = [first.as_str(), second.as_str()];
    let cases = [
        (format!("{first} commit 9\n{second} commit 10\n"), true),
        (format!("{first} commit 9\n"), false),
        (format!("{second} commit 9\n{first} commit 10\n"), false),
        (format!("{first} missing\n{second} commit 10\n"), false),
    ];

    for (index, (batch, read)) in cases.iter().enumerate() {
        // Act
        let parsed = parse_commit_sizes(batch.as_bytes(), &commits);

        // Assert
        assert_eq!(parsed.is_ok(), *read, "case {index}");
    }
    assert!(parse_commit_sizes(b"\xff", &commits[..1]).is_err());
}

/// Rewrites the commit-graph at `path` so `child` reads as having the
/// single parent `parent`, keeping the file's checksum valid, as an agent
/// that can write the repository's files could.
fn forge_graph_parent(path: &Path, child: &str, parent: &str) {
    let mut data = std::fs::read(path).expect("commit-graph");
    assert_eq!(&data[..4], b"CGPH");
    let hash_length = 20;
    let chunks = usize::from(data[6]);
    let word =
        |data: &[u8], at: usize| u32::from_be_bytes(data[at..at + 4].try_into().expect("word"));
    let offset = |data: &[u8], id: &[u8]| {
        (0..=chunks)
            .find(|index| &data[8 + 12 * index..12 + 12 * index] == id)
            .map(|index| {
                let at = 12 + 12 * index;
                usize::try_from(u64::from_be_bytes(
                    data[at..at + 8].try_into().expect("offset"),
                ))
                .expect("offset fits")
            })
            .expect("chunk")
    };
    let fanout = offset(&data, b"OIDF");
    let lookup = offset(&data, b"OIDL");
    let commits = offset(&data, b"CDAT");
    let count = usize::try_from(word(&data, fanout + 255 * 4)).expect("count fits");
    let position = |id: &str| {
        (0..count)
            .find(|index| {
                let at = lookup + index * hash_length;
                hex(&data[at..at + hash_length]) == id
            })
            .expect("commit in the graph")
    };
    let row = commits + position(child) * (hash_length + 16) + hash_length;
    let parent_position = u32::try_from(position(parent)).expect("position fits");
    data[row..row + 4].copy_from_slice(&parent_position.to_be_bytes());
    data[row + 4..row + 8].copy_from_slice(&0x7000_0000_u32.to_be_bytes());
    let body_length = data.len() - hash_length;
    let mut hasher = Sha1::new();
    hasher.update(&data[..body_length]);
    let digest = hasher.finalize();
    data[body_length..].copy_from_slice(&digest);
    std::fs::remove_file(path).expect("read-only commit-graph removed");
    std::fs::write(path, data).expect("commit-graph forged");
}

#[tokio::test]
async fn a_commit_reaches_another_only_through_parents_it_records() {
    // Arrange: base ← middle ← tip, an unrelated root, and a commit-graph
    // that says the tip's parent is the root.
    let repository = Repository::new();
    let middle = repository.commit("Middle");
    let tip = repository.commit("Tip");
    let root = repository.raw(&[], "", b"Root");
    let large = repository.raw(&[&repository.base], "", &vec![b'x'; MAX_COMMIT_BYTES]);
    let left = repository.raw(&[&middle], "", b"Left");
    let right = repository.raw(&[&middle], "", b"Right");
    let diamond = repository.raw(&[&left, &right], "", b"Merge");
    git(&repository.path, &["commit-graph", "write", "--reachable"]);
    forge_graph_parent(
        &repository.path.join(".git/objects/info/commit-graph"),
        &tip,
        &repository.base,
    );
    let reach = |base: &str, head: &str| {
        commit_reaches(repository.path.clone(), base.to_string(), head.to_string())
    };

    // Act
    let found = [
        reach(&repository.base, &tip).await,
        reach(&middle, &middle).await,
        reach(&root, &tip).await,
        reach(&repository.base, &root).await,
        reach(&middle, &large).await,
        reach(&root, &diamond).await,
    ];

    // Assert
    assert_eq!(
        found.map(|reach| reach.expect("read")),
        [
            CommitReach::Reaches,
            CommitReach::Reaches,
            CommitReach::DoesNotReach,
            CommitReach::DoesNotReach,
            CommitReach::TooFar,
            CommitReach::DoesNotReach,
        ]
    );
}

#[tokio::test]
async fn a_commit_of_exactly_the_bound_is_read_and_one_byte_more_is_not() {
    // Arrange: two commits whose objects take the bound and one byte more.
    let repository = Repository::new();
    let sized = |parent: &str, size: usize| {
        let tree = output(&repository.path, &["rev-parse", "HEAD^{tree}"]);
        let headers = format!(
            "tree {tree}\nparent {parent}\nauthor A <a@example.com> 1 +0000\ncommitter A \
             <a@example.com> 1 +0000\n\n"
        );
        let mut object = headers.into_bytes();
        object.resize(size, b'x');

        repository.write_commit(&object)
    };
    let at_bound = sized(&repository.base, MAX_COMMIT_BYTES);
    let past_bound = sized(&repository.base, MAX_COMMIT_BYTES + 1);

    // Act
    let at = repository.read(&at_bound).await.expect("range read");
    let past = repository.read(&past_bound).await.expect("range read");

    // Assert
    assert!(matches!(at, CommitRange::Commits(messages) if messages.len() == 1));
    assert_eq!(past, CommitRange::CommitTooLarge);
}

#[tokio::test]
async fn a_nul_among_the_headers_or_a_tag_for_head_is_never_plain() {
    // Arrange: a commit whose author holds a NUL byte, and an annotated tag
    // named as the head.
    let repository = Repository::new();
    let tree = output(&repository.path, &["rev-parse", "HEAD^{tree}"]);
    let nul = repository.write_commit(
        format!(
            "tree {tree}\nparent {}\nauthor A\0B <a@example.com> 1 +0000\ncommitter A \
             <a@example.com> 1 +0000\n\nAdd the api",
            repository.base
        )
        .as_bytes(),
    );
    let tagged = repository.commit("Tagged");
    git(&repository.path, &["tag", "-a", "-m", "Tag", "v1", &tagged]);
    let tag = output(&repository.path, &["rev-parse", "v1"]);

    // Act
    let with_nul = repository.read(&nul).await.expect("range read");
    let with_tag = repository.read(&tag).await.expect("range read");

    // Assert
    assert_eq!(messages_of(&with_nul), Some(vec![CommitMessage::Opaque]));
    assert_eq!(with_tag, CommitRange::ReachesBelowBase);
}

#[tokio::test]
async fn a_missing_object_fetches_nothing_whatever_the_repository_configures() {
    // Arrange: the repository is a partial clone whose fetch program leaves
    // a mark, and a commit in the range has no object.
    let repository = Repository::new();
    let missing = repository.commit("One");
    let head = repository.commit("Two");
    let mark = repository.path.with_file_name("fetched");
    for (key, value) in [
        ("extensions.partialClone", "origin"),
        ("remote.origin.url", "/nowhere.git"),
        ("remote.origin.promisor", "true"),
        (
            "remote.origin.uploadpack",
            &format!("touch '{}'; false", mark.display()),
        ),
    ] {
        git(&repository.path, &["config", key, value]);
    }
    let loose = repository
        .path
        .join(".git/objects")
        .join(&missing[..2])
        .join(&missing[2..]);
    std::fs::remove_file(loose).expect("object removed");

    // Act
    let range = repository.read(&head).await;
    let resolved = crate::sync::ref_hash(repository.path.clone(), missing.clone()).await;

    // Assert
    assert!(range.is_err(), "{range:?}");
    assert!(resolved.is_err(), "{resolved:?}");
    assert!(!mark.exists(), "the fetch program ran");
}

#[test]
fn every_history_read_uses_no_commit_graph() {
    // Act
    let command = history_read(Path::new("repository"), &["rev-list"], None);

    // Assert
    assert_eq!(command.arguments[..2], ["-c", "core.commitGraph=false"]);
}

#[tokio::test]
async fn each_commit_names_its_id_author_and_committer_as_its_headers_hold_them() {
    // Arrange: a commit written and committed by two people, and above it
    // one whose author header names no `name <email>`.
    let repository = Repository::new();
    let tree = output(&repository.path, &["rev-parse", "HEAD^{tree}"]);
    let named = repository.write_commit(
        format!(
            "tree {tree}\nparent {}\nauthor Ann Writer <ann@example.com> 1 +0000\ncommitter Cy \
             <cy@example.com> 2 +0100\n\nAdd the api",
            repository.base
        )
        .as_bytes(),
    );
    let unnamed = repository.write_commit(
        format!(
            "tree {tree}\nparent {named}\nauthor nobody 1 +0000\ncommitter Cy <cy@example.com> 2 \
             +0100\n\nAdd the ui"
        )
        .as_bytes(),
    );

    // Act
    let range = repository.read(&unnamed).await.expect("range read");

    // Assert
    let identity = |name: &str, email: &str| {
        Some(CommitIdentity {
            name: name.to_string(),
            email: email.to_string(),
        })
    };
    let commits = if let CommitRange::Commits(commits) = range {
        commits
    } else {
        Vec::new()
    };
    assert_eq!(
        commits
            .iter()
            .map(|commit| (
                commit.id.as_str(),
                commit.author.clone(),
                commit.committer.clone()
            ))
            .collect::<Vec<_>>(),
        [
            (
                named.as_str(),
                identity("Ann Writer", "ann@example.com"),
                identity("Cy", "cy@example.com")
            ),
            (unnamed.as_str(), None, identity("Cy", "cy@example.com")),
        ]
    );
}
