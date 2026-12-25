use std::path::PathBuf;
use std::sync::Arc;

use ag_sync::body::InviteMember;
use ag_sync::clock::SystemClock;
use ag_sync::domain::roster::RosterMember;
use ag_sync::entropy::OsEntropy;
use ag_sync::roster::Roster;
use ag_sync::service::SyncService;
use ag_sync::store::Store;
use ag_sync::store::sqlite::SqliteStore;
use ag_sync_types::review::{Lens, ReviewSchedule, Schedule};
use serde_json::Value;
use sqlx::Connection;
use tempfile::TempDir;
use tokio::sync::Notify;

use crate::admin::{Action, run};
use crate::config::{
    DecisionCommand, MemberCommand, ProjectCommand, ProjectMemberCommand, ReviewCommand,
};
use crate::operator::{self, Operator};
use crate::serve::StoreChoice;

/// A file store in a directory of its own.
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

    /// Runs `action`, as JSON when `json` is set, and returns what it
    /// printed or the error text.
    async fn run(&self, action: Action) -> Result<String, String> {
        let mut out = Vec::new();
        run(
            StoreChoice::Sqlite(self.file.clone()),
            action,
            &mut out,
            &mut Vec::new(),
        )
        .await
        .map_err(|error| error.to_string())?;

        Ok(String::from_utf8(out).expect("UTF-8 output"))
    }

    async fn members(&self, logins: &[&str]) {
        for login in logins {
            self.run(Action::Member(MemberCommand::Add {
                login: (*login).to_owned(),
            }))
            .await
            .expect("the member is added");
        }
    }

    async fn project(&self, command: ProjectCommand) -> Result<String, String> {
        self.run(Action::Operator(operator::Action::Project(command), false))
            .await
    }

    async fn json(&self, action: operator::Action) -> Value {
        let out = self
            .run(Action::Operator(action, true))
            .await
            .expect("the command answers");

        serde_json::from_str(&out).expect("one JSON document")
    }

    async fn decision(&self, command: DecisionCommand) -> Result<String, String> {
        self.run(Action::Operator(operator::Action::Decision(command), false))
            .await
    }

    async fn review(&self, command: ReviewCommand) -> Result<String, String> {
        self.run(Action::Operator(operator::Action::Review(command), false))
            .await
    }

    /// Creates the project `acme` owned by `alice` with one repository.
    async fn acme(&self) {
        self.members(&["alice"]).await;
        self.project(create("acme", "alice"))
            .await
            .expect("the project is created");
    }
}

/// The identifier of the first member of a roster.
const ALICE: u64 = ag_sync::domain::roster::FIRST_ID;

fn create(key: &str, owner: &str) -> ProjectCommand {
    ProjectCommand::Create {
        key: key.to_owned(),
        name: "Acme".to_owned(),
        owner: owner.to_owned(),
        repositories: vec!["acme/app".to_owned()],
    }
}

fn show(key: &str) -> ProjectCommand {
    ProjectCommand::Show {
        key: key.to_owned(),
    }
}

fn add_to(key: &str, login: &str) -> ProjectCommand {
    ProjectCommand::Member {
        command: ProjectMemberCommand::Add {
            key: key.to_owned(),
            login: login.to_owned(),
        },
    }
}

fn remove_from(key: &str, login: &str) -> ProjectCommand {
    ProjectCommand::Member {
        command: ProjectMemberCommand::Remove {
            key: key.to_owned(),
            login: login.to_owned(),
        },
    }
}

fn members_of(key: &str) -> ProjectCommand {
    ProjectCommand::Member {
        command: ProjectMemberCommand::List {
            key: key.to_owned(),
        },
    }
}

#[tokio::test]
async fn a_project_is_created_listed_shown_and_changes_its_repositories() {
    // Arrange
    let fixture = Fixture::new();
    fixture.members(&["alice", "bob"]).await;

    // Act
    let created = fixture.project(create("acme", "ALICE")).await;
    let other = fixture
        .project(ProjectCommand::Create {
            key: "beta".to_owned(),
            name: "Beta".to_owned(),
            owner: "bob".to_owned(),
            repositories: Vec::new(),
        })
        .await;
    let listed = fixture.project(ProjectCommand::List).await;
    let shown = fixture.project(show("acme")).await;
    let changed = fixture
        .project(ProjectCommand::Repositories {
            key: "acme".to_owned(),
            add: vec!["acme/docs".to_owned(), "acme/site".to_owned()],
            remove: Vec::new(),
        })
        .await;
    let held = fixture
        .project(ProjectCommand::Repositories {
            key: "acme".to_owned(),
            add: Vec::new(),
            remove: vec!["acme/app".to_owned()],
        })
        .await;
    let after = fixture.project(show("acme")).await;

    // Assert
    assert_eq!(created, Ok("acme\tAcme\talice\tacme/app\n".to_owned()));
    assert_eq!(other, Ok("beta\tBeta\tbob\t\n".to_owned()));
    assert_eq!(
        listed,
        Ok("acme\tAcme\talice\tacme/app\nbeta\tBeta\tbob\t\n".to_owned())
    );
    assert_eq!(
        shown,
        Ok(format!(
            "key\tacme\nname\tAcme\nowner\talice\nrepositories\tacme/app\nagents decide\ton\n{}",
            format_args!("member\t{ALICE}\talice\towner\n")
        ))
    );
    assert_eq!(
        changed,
        Ok("acme\tAcme\talice\tacme/app,acme/docs,acme/site\n".to_owned())
    );
    assert!(held.is_err_and(|error| error.contains("open tasks name")));
    assert!(after.is_ok_and(|text| text.contains("repositories\tacme/app,acme/docs,acme/site\n")));
}

#[tokio::test]
async fn whether_agents_decide_is_on_until_the_operator_turns_it_off() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;
    let switch = |key: &str, on: bool| ProjectCommand::AgentsDecide {
        key: key.to_owned(),
        on,
    };

    // Act
    let off = fixture.project(switch("acme", false)).await;
    let shown = fixture.project(show("acme")).await;
    let listed = fixture
        .json(operator::Action::Project(ProjectCommand::List))
        .await;
    let on = fixture.project(switch("acme", true)).await;
    let unknown = fixture.project(switch("beta", true)).await;

    // Assert
    assert_eq!(off, Ok("agents decide\toff\n".to_owned()));
    assert!(shown.is_ok_and(|text| text.contains("agents decide\toff\n")));
    assert_eq!(listed[0]["agents_decide"], false);
    assert_eq!(on, Ok("agents decide\ton\n".to_owned()));
    assert_eq!(
        unknown,
        Err("no project of a member has that key".to_owned())
    );
}

#[tokio::test]
async fn a_command_prints_json_when_asked() {
    // Arrange
    let fixture = Fixture::new();
    fixture.members(&["alice", "bob", "carol"]).await;

    // Act
    let created = fixture
        .json(operator::Action::Project(create("acme", "alice")))
        .await;
    let listed = fixture
        .json(operator::Action::Project(ProjectCommand::List))
        .await;
    fixture
        .project(add_to("acme", "bob"))
        .await
        .expect("bob joins");
    let shown = fixture.json(operator::Action::Project(show("acme"))).await;
    let joined = fixture
        .json(operator::Action::Project(members_of("acme")))
        .await;
    let added = fixture
        .json(operator::Action::Project(add_to("acme", "carol")))
        .await;

    // Assert
    assert_eq!(created["key"], "acme");
    assert_eq!(created["owner"], "alice");
    assert_eq!(created["repositories"][0], "acme/app");
    assert_eq!(listed.as_array().map(Vec::len), Some(1));
    assert_eq!(listed[0]["name"], "Acme");
    assert_eq!(shown["owner"], "alice");
    assert_eq!(shown["members"][1]["login"], "bob");
    assert_eq!(shown["members"][1]["role"], "member");
    assert_eq!(joined.as_array().map(Vec::len), Some(2));
    assert_eq!(joined[0]["role"], "owner");
    assert_eq!(added.as_array().map(Vec::len), Some(3));
    assert_eq!(added[2]["login"], "carol");
    assert_eq!(added[2]["role"], "member");
}

#[tokio::test]
async fn a_refused_project_command_names_its_reason() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;

    // Act
    let unknown_owner = fixture.project(create("beta", "carol")).await;
    let taken = fixture.project(create("acme", "alice")).await;
    let malformed = fixture.project(create("Not A Key", "alice")).await;
    let unnamed = fixture.project(show("beta")).await;
    let bad_key = fixture.project(show("NOT A KEY")).await;
    let bad_repository = fixture
        .project(ProjectCommand::Repositories {
            key: "acme".to_owned(),
            add: vec!["no-slash".to_owned()],
            remove: Vec::new(),
        })
        .await;

    // Assert
    assert_eq!(unknown_owner, Err("no member has that login".to_owned()));
    assert_eq!(taken, Err("a project has that key".to_owned()));
    assert!(malformed.is_err_and(|error| error.starts_with("key must be")));
    assert_eq!(
        unnamed,
        Err("no project of a member has that key".to_owned())
    );
    assert!(bad_key.is_err_and(|error| error.starts_with("key must be")));
    assert!(bad_repository.is_err());
}

#[tokio::test]
async fn a_member_joins_a_project_at_once_and_leaves_it_before_the_roster_removes_it() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;
    fixture.members(&["bob"]).await;

    // Act
    let added = fixture.project(add_to("acme", "BOB")).await;
    let again = fixture.project(add_to("acme", "bob")).await;
    let listed = fixture.project(members_of("acme")).await;
    let stuck = fixture
        .run(Action::Member(MemberCommand::Remove {
            login: "bob".to_owned(),
        }))
        .await;
    let removed = fixture.project(remove_from("acme", "bob")).await;
    let missing = fixture.project(remove_from("acme", "bob")).await;
    let owner = fixture.project(remove_from("acme", "alice")).await;
    let unknown = fixture.project(add_to("acme", "carol")).await;
    let freed = fixture
        .run(Action::Member(MemberCommand::Remove {
            login: "bob".to_owned(),
        }))
        .await;

    // Assert
    assert_eq!(
        added,
        Ok(format!(
            "{ALICE}\talice\towner\n{}\tbob\tmember\n",
            ALICE + 1
        ))
    );
    assert_eq!(
        again,
        Err("that member belongs to the project already".to_owned())
    );
    assert_eq!(
        listed,
        Ok(format!(
            "{ALICE}\talice\towner\n{}\tbob\tmember\n",
            ALICE + 1
        ))
    );
    assert!(stuck.is_err_and(|error| error.contains("still belongs to a project")));
    assert_eq!(removed, Ok(String::new()));
    assert_eq!(
        missing,
        Err("that member does not belong to the project".to_owned())
    );
    assert_eq!(owner, Err("the owner cannot leave the project".to_owned()));
    assert_eq!(unknown, Err("no member has that login".to_owned()));
    assert_eq!(freed, Ok(String::new()));
}

#[tokio::test]
async fn standing_decisions_are_set_listed_and_revoked() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;
    let set = |topic: &str, text: &str| DecisionCommand::Set {
        project: "acme".to_owned(),
        topic: topic.to_owned(),
        text: text.to_owned(),
    };
    let list = DecisionCommand::List {
        project: "acme".to_owned(),
    };

    // Act
    let empty = fixture
        .decision(DecisionCommand::List {
            project: "acme".to_owned(),
        })
        .await;
    let merge = fixture
        .decision(set("merge", "Merge\ngreen pull requests"))
        .await;
    let takeover = fixture.decision(set("takeover", "Never")).await;
    let listed = fixture.decision(list).await;
    let revoked = fixture
        .decision(DecisionCommand::Revoke {
            project: "acme".to_owned(),
            topic: "takeover".to_owned(),
        })
        .await;
    let json = fixture
        .json(operator::Action::Decision(DecisionCommand::List {
            project: "acme".to_owned(),
        }))
        .await;
    let always = fixture.decision(set("release", "Yes")).await;
    let unknown = fixture.decision(set("lunch", "Yes")).await;
    let missing = fixture
        .decision(DecisionCommand::Revoke {
            project: "beta".to_owned(),
            topic: "merge".to_owned(),
        })
        .await;

    // Assert
    assert_eq!(empty, Ok(String::new()));
    assert_eq!(
        merge,
        Ok("merge\talice\tMerge green pull requests\n".to_owned())
    );
    assert_eq!(takeover, Ok("takeover\talice\tNever\n".to_owned()));
    assert_eq!(
        listed,
        Ok("merge\talice\tMerge green pull requests\ntakeover\talice\tNever\n".to_owned())
    );
    assert_eq!(revoked, Ok(String::new()));
    assert_eq!(json.as_array().map(Vec::len), Some(1));
    assert_eq!(json[0]["topic"], "merge");
    assert!(always.is_err());
    assert!(unknown.is_err_and(|error| error.starts_with("topic must be one of")));
    assert_eq!(
        missing,
        Err("no project of a member has that key".to_owned())
    );
}

#[tokio::test]
async fn review_schedules_are_set_listed_removed_and_preset() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;
    let set = |lens: &str, every_days: Option<u64>, milestone: Option<u64>| ReviewCommand::Set {
        project: "acme".to_owned(),
        lens: lens.to_owned(),
        enabled: None,
        every_days,
        milestone,
        on_dependency_change: None,
        scope: Some("Advisories\nand secrets".to_owned()),
        time_box_hours: None,
    };
    let list = || ReviewCommand::List {
        project: "acme".to_owned(),
    };

    // Act
    let empty = fixture.review(list()).await;
    let without_milestone = fixture.review(set("security", None, None)).await;
    let security = fixture.review(set("security", Some(7), Some(1))).await;
    let docs = fixture.review(set("docs", None, Some(1))).await;
    let listed = fixture.review(list()).await;
    let removed = fixture
        .review(ReviewCommand::Remove {
            project: "acme".to_owned(),
            lens: "docs".to_owned(),
        })
        .await;
    let preset = fixture
        .review(ReviewCommand::Preset {
            project: "acme".to_owned(),
            milestone: 1,
        })
        .await;
    let json = fixture.json(operator::Action::Review(list())).await;
    let unknown = fixture.review(set("speed", None, Some(1))).await;
    let missing = fixture
        .review(ReviewCommand::List {
            project: "beta".to_owned(),
        })
        .await;

    // Assert
    assert_eq!(empty, Ok(String::new()));
    assert!(without_milestone.is_err_and(|error| error.starts_with("milestone must be set")));
    assert_eq!(
        security,
        Ok("security\ton\t7\t4\tM1\t-\tAdvisories and secrets\n".to_owned())
    );
    assert_eq!(
        docs,
        Ok("docs\ton\t30\t2\tM1\t-\tAdvisories and secrets\n".to_owned())
    );
    assert_eq!(
        listed,
        Ok("security\ton\t7\t4\tM1\t-\tAdvisories and \
            secrets\ndocs\ton\t30\t2\tM1\t-\tAdvisories and secrets\n"
            .to_owned())
    );
    assert_eq!(removed, Ok(String::new()));
    let preset = preset.expect("the preset applies");
    assert_eq!(preset.lines().count(), 6);
    assert!(preset.starts_with("board\ton\t1\t1\tM1\t-\t"));
    assert_eq!(json.as_array().map(Vec::len), Some(6));
    assert_eq!(json[1]["schedule"]["lens"], "security");
    assert_eq!(json[1]["schedule"]["every_days"], 7);
    assert!(unknown.is_err_and(|error| error.starts_with("lens must be one of")));
    assert_eq!(
        missing,
        Err("no project of a member has that key".to_owned())
    );
}

#[test]
fn a_schedule_line_says_when_the_next_review_is_due() {
    // Arrange
    let kept = ReviewSchedule {
        schedule: Schedule {
            enabled: false,
            every_days: 30,
            lens: Lens::Docs,
            milestone: 2,
            next_due_at_ms: Some(1_234),
            on_dependency_change: false,
            scope: "Documents".to_owned(),
            time_box_hours: 2,
        },
        updated_at_ms: 5,
        updated_by: "alice".to_owned(),
    };
    let mut line = Vec::new();

    // Act
    operator::schedule_line(&mut line, &kept).expect("a vector takes the line");

    // Assert
    assert_eq!(line, b"docs\toff\t30\t2\tM2\t1234\tDocuments\n");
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
    fixture.acme().await;
    let choice = || StoreChoice::Sqlite(fixture.file.clone());

    // Act
    let text = run(
        choice(),
        Action::Operator(operator::Action::Project(ProjectCommand::List), false),
        &mut ClosedPipe,
        &mut Vec::new(),
    )
    .await;
    let json = run(
        choice(),
        Action::Operator(operator::Action::Project(ProjectCommand::List), true),
        &mut ClosedPipe,
        &mut Vec::new(),
    )
    .await;

    // Assert
    for outcome in [text, json] {
        assert!(outcome.is_err_and(|error| error.to_string().contains("pipe")));
    }
}

#[tokio::test]
async fn a_member_that_left_the_roster_while_it_joined_is_taken_out_again() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;
    let store: Arc<dyn Store> = Arc::new(
        SqliteStore::open(&fixture.file)
            .await
            .expect("the file opens"),
    );
    let roster = Roster::new(
        Arc::clone(&store),
        Arc::new(SystemClock),
        Arc::new(OsEntropy),
    );
    let service = SyncService::new(
        store,
        Arc::new(SystemClock),
        Arc::new(OsEntropy),
        1_000,
        Arc::new(Notify::new()),
    );
    let operator = Operator {
        json: false,
        roster: &roster,
        service: &service,
    };
    let owned = operator.find("acme").await.expect("the project is found");
    let ghost = RosterMember {
        added_at_ms: 0,
        id: ALICE + 50,
        login: "ghost".to_owned(),
    };
    let invitation = service
        .invite(
            &owned.access,
            &InviteMember {
                github_id: ghost.id,
            },
        )
        .await
        .expect("the invitation is made");
    service
        .accept_invitation(ghost.id, &invitation.id)
        .await
        .expect("the invitation is accepted");

    // Act
    let outcome = operator.confirm(&owned, &ghost).await;
    let members = service
        .members(&owned.access)
        .await
        .expect("the members are listed");

    // Assert
    assert!(outcome.is_err_and(|error| error.to_string().contains("left the roster")));
    assert_eq!(members.members.len(), 1);
}

#[tokio::test]
async fn a_roster_that_cannot_be_read_leaves_the_member_that_joined_in_the_project() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;
    fixture.members(&["bob"]).await;
    fixture
        .project(add_to("acme", "bob"))
        .await
        .expect("bob joins");
    let store: Arc<dyn Store> = Arc::new(
        SqliteStore::open(&fixture.file)
            .await
            .expect("the file opens"),
    );
    let roster = Roster::new(
        Arc::clone(&store),
        Arc::new(SystemClock),
        Arc::new(OsEntropy),
    );
    let service = SyncService::new(
        store,
        Arc::new(SystemClock),
        Arc::new(OsEntropy),
        1_000,
        Arc::new(Notify::new()),
    );
    let operator = Operator {
        json: false,
        roster: &roster,
        service: &service,
    };
    let owned = operator.find("acme").await.expect("the project is found");
    let bob = roster.member("bob").await.expect("bob is on the roster");
    let mut connection =
        sqlx::SqliteConnection::connect(&format!("sqlite://{}", fixture.file.display()))
            .await
            .expect("the file opens");
    sqlx::query("DROP TABLE roster")
        .execute(&mut connection)
        .await
        .expect("the table drops");

    // Act
    let outcome = operator.confirm(&owned, &bob).await;
    let members = service
        .members(&owned.access)
        .await
        .expect("the members are listed");

    // Assert
    assert!(outcome.is_err_and(|error| !error.to_string().contains("left the roster")));
    assert_eq!(members.members.len(), 2);
}

#[path = "operator_rule_test.rs"]
mod rules;
