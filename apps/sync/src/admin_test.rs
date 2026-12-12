use std::path::{Path, PathBuf};

use ag_sync::domain::refusal::Refusal;
use ag_sync::domain::roster::FIRST_ID as FIRST;
use sqlx::Connection;
use tempfile::TempDir;

use crate::admin::{Action, refusal_text, run};
use crate::config::{MemberCommand, TokenCommand};
use crate::serve::StoreChoice;

/// A file store in a directory of its own, and what commands printed.
struct Fixture {
    _directory: TempDir,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = TempDir::new().expect("temporary directory");
        let file = directory.path().join("sync.db");

        Self {
            _directory: directory,
            file,
        }
    }

    /// Runs `action` on the file, and returns what it printed to standard
    /// output and as a note, or the error text.
    async fn run(&self, action: Action) -> Result<(String, String), String> {
        let (mut out, mut notes) = (Vec::new(), Vec::new());
        run(
            StoreChoice::Sqlite(self.file.clone()),
            action,
            &mut out,
            &mut notes,
        )
        .await
        .map_err(|error| error.to_string())?;

        Ok((
            String::from_utf8(out).expect("UTF-8 output"),
            String::from_utf8(notes).expect("UTF-8 notes"),
        ))
    }

    async fn member(&self, command: MemberCommand) -> Result<(String, String), String> {
        self.run(Action::Member(command)).await
    }

    async fn token(&self, command: TokenCommand) -> Result<(String, String), String> {
        self.run(Action::Token(command)).await
    }
}

fn add(login: &str) -> MemberCommand {
    MemberCommand::Add {
        login: login.to_owned(),
    }
}

fn create(login: &str, name: &str) -> TokenCommand {
    TokenCommand::Create {
        login: login.to_owned(),
        name: name.to_owned(),
    }
}

fn list(login: &str) -> TokenCommand {
    TokenCommand::List {
        login: login.to_owned(),
    }
}

#[tokio::test]
async fn members_are_added_listed_and_removed() {
    // Arrange
    let fixture = Fixture::new();

    // Act
    let added = fixture.member(add("alice")).await;
    fixture.member(add("bob")).await.expect("bob is added");
    let listed = fixture.member(MemberCommand::List).await;
    let removed = fixture
        .member(MemberCommand::Remove {
            login: "bob".to_owned(),
        })
        .await;
    let after = fixture.member(MemberCommand::List).await;

    // Assert
    assert_eq!(added, Ok((format!("{FIRST}\talice\n"), String::new())));
    assert_eq!(
        listed.map(|(out, _)| out),
        Ok(format!("{FIRST}\talice\n{}\tbob\n", FIRST + 1))
    );
    assert_eq!(removed, Ok((String::new(), String::new())));
    assert_eq!(after.map(|(out, _)| out), Ok(format!("{FIRST}\talice\n")));
}

#[tokio::test]
async fn a_refused_member_command_names_its_reason() {
    // Arrange
    let fixture = Fixture::new();
    fixture.member(add("alice")).await.expect("alice is added");

    // Act
    let taken = fixture.member(add("ALICE")).await;
    let malformed = fixture.member(add("two words")).await;
    let missing = fixture
        .member(MemberCommand::Remove {
            login: "carol".to_owned(),
        })
        .await;

    // Assert
    assert!(taken.is_err_and(|error| error.starts_with("login is held")));
    assert!(malformed.is_err_and(|error| error.starts_with("login must be")));
    assert_eq!(missing, Err("no member has that login".to_owned()));
}

#[tokio::test]
async fn a_token_is_printed_once_and_listed_without_its_secret() {
    // Arrange
    let fixture = Fixture::new();
    fixture.member(add("alice")).await.expect("alice is added");

    // Act
    let (secret, note) = fixture
        .token(create("alice", "laptop"))
        .await
        .expect("the token is created");
    let (listing, _) = fixture
        .token(list("alice"))
        .await
        .expect("the tokens are listed");

    // Assert
    let secret = secret.trim_end();
    assert!(secret.starts_with("ags_") && secret.len() == 68);
    let columns: Vec<&str> = listing.trim_end().split('\t').collect();
    assert_eq!(columns.len(), 4, "{listing}");
    assert!(columns[0].starts_with("tok_"));
    assert_eq!((columns[1], columns[3]), ("laptop", "-"));
    assert!(
        note.contains(columns[0]) && !note.contains(secret),
        "{note}"
    );
    assert!(!listing.contains(secret));
}

#[tokio::test]
async fn a_revoked_token_leaves_the_list_and_a_missing_one_is_refused() {
    // Arrange
    let fixture = Fixture::new();
    fixture.member(add("alice")).await.expect("alice is added");
    fixture
        .token(create("alice", "laptop"))
        .await
        .expect("the token is created");
    let (listing, _) = fixture
        .token(list("alice"))
        .await
        .expect("the tokens are listed");
    let id = listing
        .split('\t')
        .next()
        .expect("an identifier")
        .to_owned();

    // Act
    let revoked = fixture
        .token(TokenCommand::Revoke {
            login: "alice".to_owned(),
            id: id.clone(),
        })
        .await;
    let again = fixture
        .token(TokenCommand::Revoke {
            login: "alice".to_owned(),
            id,
        })
        .await;
    let after = fixture.token(list("alice")).await;
    let unknown = fixture.token(create("carol", "laptop")).await;

    // Assert
    assert_eq!(revoked, Ok((String::new(), String::new())));
    assert_eq!(
        again,
        Err("token_id names no token of the member".to_owned())
    );
    assert_eq!(after, Ok((String::new(), String::new())));
    assert_eq!(unknown, Err("no member has that login".to_owned()));
}

#[tokio::test]
async fn a_store_that_cannot_be_opened_fails_the_command() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let blocked: &Path = directory.path();

    // Act
    let outcome = run(
        StoreChoice::Sqlite(blocked.to_owned()),
        Action::Member(MemberCommand::List),
        &mut Vec::new(),
        &mut Vec::new(),
    )
    .await;

    // Assert
    assert!(outcome.is_err());
}

/// A writer that refuses everything, like a closed pipe.
struct ClosedPipe;

impl std::io::Write for ClosedPipe {
    fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_closed_output_fails_the_command_that_prints() {
    // Arrange
    let fixture = Fixture::new();
    fixture.member(add("alice")).await.expect("alice is added");
    fixture
        .token(create("alice", "laptop"))
        .await
        .expect("the token is created");
    let choice = || StoreChoice::Sqlite(fixture.file.clone());

    // Act
    let outcomes = [
        run(
            choice(),
            Action::Member(add("bob")),
            &mut ClosedPipe,
            &mut Vec::new(),
        )
        .await,
        run(
            choice(),
            Action::Member(MemberCommand::List),
            &mut ClosedPipe,
            &mut Vec::new(),
        )
        .await,
        run(
            choice(),
            Action::Token(list("alice")),
            &mut ClosedPipe,
            &mut Vec::new(),
        )
        .await,
        run(
            choice(),
            Action::Token(create("alice", "phone")),
            &mut Vec::new(),
            &mut ClosedPipe,
        )
        .await,
        run(
            choice(),
            Action::Token(create("alice", "tablet")),
            &mut ClosedPipe,
            &mut Vec::new(),
        )
        .await,
    ];

    // Assert
    for outcome in outcomes {
        assert!(outcome.is_err_and(|error| error.to_string().contains("pipe")));
    }
}

#[tokio::test]
async fn a_store_that_fails_midway_fails_the_command_with_its_own_reason() {
    // Arrange
    let fixture = Fixture::new();
    fixture
        .member(MemberCommand::List)
        .await
        .expect("the file is created");
    let mut connection =
        sqlx::SqliteConnection::connect(&format!("sqlite://{}", fixture.file.display()))
            .await
            .expect("the file opens");
    sqlx::query("DROP TABLE roster")
        .execute(&mut connection)
        .await
        .expect("the table drops");

    // Act
    let outcome = fixture.member(MemberCommand::List).await;

    // Assert
    assert!(outcome.is_err_and(|error| !error.starts_with("no member")));
}

#[test]
fn a_refusal_no_command_causes_is_worded_without_its_internals() {
    // Arrange
    let task: ag_sync_types::model::TaskSummary = serde_json::from_value(serde_json::json!({
        "holder": null,
        "milestone": 1,
        "number": 7,
        "state": "unclaimed",
        "title": "Add search",
        "updated_at_ms": 0
    }))
    .expect("a task summary");
    let refusals = [
        Refusal::NotOwner,
        Refusal::PossibleDuplicates {
            blocking: vec![task],
            named: Vec::new(),
        },
    ];

    // Act
    let texts = refusals.map(|refusal| refusal_text(&refusal));

    // Assert
    assert_eq!(texts[0], "the service refused the request");
    assert_eq!(
        texts[1],
        "open tasks may describe the same work: #7 Add search"
    );
}
