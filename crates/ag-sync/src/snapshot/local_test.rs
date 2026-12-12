use tempfile::TempDir;

use super::{LocalCheckouts, UNKNOWN_COMMIT};
use crate::snapshot::port::{RepositorySnapshots, Unavailable};
use crate::snapshot::test_support::{COMMIT, Fixture, TestResult};

const OTHER_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// Returns the commit of a checkout whose `.git` holds `files`.
async fn commit_of(files: &[(&str, &str)]) -> TestResult<String> {
    let checkout = Fixture::new()?;
    std::fs::remove_dir_all(checkout.path(".git"))?;
    for (relative, contents) in files {
        checkout.write(relative, contents)?;
    }
    let adapter = LocalCheckouts::new().with_checkout("acme/widgets", checkout.root());

    Ok(adapter
        .snapshot("acme/widgets")
        .await
        .map_err(|reason| reason.to_string())?
        .commit()
        .to_owned())
}

#[tokio::test]
async fn it_serves_a_configured_directory_at_its_checked_out_commit() -> TestResult {
    // Arrange
    let checkout = Fixture::new()?;
    let adapter = LocalCheckouts::new().with_checkout("acme/widgets", checkout.root());

    // Act
    let snapshot = adapter.snapshot("acme/widgets").await;

    // Assert
    let snapshot = snapshot.map_err(|reason| reason.to_string())?;
    assert_eq!(snapshot.root(), checkout.root());
    assert_eq!(snapshot.commit(), COMMIT);

    Ok(())
}

#[tokio::test]
async fn it_matches_a_repository_without_regard_to_case() -> TestResult {
    // Arrange
    let checkout = Fixture::new()?;
    let adapter = LocalCheckouts::new().with_checkout("Acme/Widgets", checkout.root());

    // Act
    let snapshot = adapter.snapshot("ACME/widgets").await;

    // Assert
    assert!(snapshot.is_ok());

    Ok(())
}

#[tokio::test]
async fn it_refuses_a_repository_that_is_not_configured() -> TestResult {
    // Arrange
    let checkout = Fixture::new()?;
    let adapter = LocalCheckouts::new().with_checkout("acme/widgets", checkout.root());

    // Act
    let answers = [
        adapter.snapshot("acme/gadgets").await.err(),
        adapter.snapshot("").await.err(),
        LocalCheckouts::new().snapshot("acme/widgets").await.err(),
    ];

    // Assert
    assert_eq!(answers, [Some(Unavailable::NotServed); 3]);

    Ok(())
}

#[tokio::test]
async fn it_reports_a_configured_directory_that_is_not_a_directory() -> TestResult {
    // Arrange
    let checkout = Fixture::new()?;
    let adapter = LocalCheckouts::new()
        .with_checkout("acme/missing", checkout.path("nowhere"))
        .with_checkout("acme/file", checkout.path("README.md"));

    // Act
    let answers = [
        adapter.snapshot("acme/missing").await.err(),
        adapter.snapshot("acme/file").await.err(),
    ];

    // Assert
    assert_eq!(answers, [Some(Unavailable::Unreadable); 2]);

    Ok(())
}

#[tokio::test]
async fn it_reads_a_commit_from_a_detached_head() -> TestResult {
    // Arrange
    let head = format!("{OTHER_COMMIT}\n");

    // Act
    let commit = commit_of(&[(".git/HEAD", &head)]).await?;

    // Assert
    assert_eq!(commit, OTHER_COMMIT);

    Ok(())
}

#[tokio::test]
async fn it_reads_a_commit_from_the_packed_refs() -> TestResult {
    // Arrange
    let packed = format!(
        "# pack-refs with: peeled\n{COMMIT} refs/heads/other\n{OTHER_COMMIT} \
         refs/heads/main\n^{COMMIT}\n"
    );

    // Act
    let commit = commit_of(&[
        (".git/HEAD", "ref: refs/heads/main\n"),
        (".git/packed-refs", &packed),
    ])
    .await?;

    // Assert
    assert_eq!(commit, OTHER_COMMIT);

    Ok(())
}

#[tokio::test]
async fn it_reports_an_unknown_commit_when_the_head_names_none() -> TestResult {
    // Arrange
    let cases: [&[(&str, &str)]; 9] = [
        &[],
        &[(".git/HEAD/inner", "text")],
        &[(".git/HEAD", "ref: refs/heads/main\n")],
        &[
            (".git/HEAD", "ref: refs/heads/main\n"),
            (".git/packed-refs", "# pack-refs\n^abc\n"),
        ],
        &[
            (".git/HEAD", "ref: refs/heads/main\n"),
            (".git/refs/heads/main", "not a commit\n"),
        ],
        &[(".git/HEAD", "ref: ../outside\n"), ("outside", COMMIT)],
        &[(".git/HEAD", "ref: refs/../HEAD\n")],
        &[(".git/HEAD", "ref: refs//main\n")],
        &[(".git/HEAD", "main\n")],
    ];

    for files in cases {
        // Act
        let commit = commit_of(files).await?;

        // Assert
        assert_eq!(commit, UNKNOWN_COMMIT, "{files:?}");
    }

    Ok(())
}

#[tokio::test]
async fn it_does_not_need_a_git_directory() -> TestResult {
    // Arrange
    let plain = TempDir::new()?;
    let adapter = LocalCheckouts::new().with_checkout("acme/widgets", plain.path());

    // Act
    let snapshot = adapter.snapshot("acme/widgets").await;

    // Assert
    let snapshot = snapshot.map_err(|reason| reason.to_string())?;
    assert_eq!(snapshot.commit(), UNKNOWN_COMMIT);

    Ok(())
}
