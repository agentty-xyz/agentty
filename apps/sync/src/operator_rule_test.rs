//! The commands for the rules of a project, and for the recorded decisions a
//! rule is made from.

use std::sync::Arc;

use ag_sync::clock::SystemClock;
use ag_sync::domain::account::Account;
use ag_sync::domain::project::{ProjectAccess, ProjectId, ProjectKey};
use ag_sync::entropy::OsEntropy;
use ag_sync::service::SyncService;
use ag_sync::store::sqlite::SqliteStore;
use ag_sync_types::decision_record::{AgentDecision, DecisionSubject};
use ag_sync_types::human_input::Topic;
use serde_json::json;
use tokio::sync::Notify;

use super::{ALICE, Fixture};
use crate::config::{ApprovedRule, DecisionCommand, RuleCommand};
use crate::operator;

/// Returns the rule `text` on which store to use, made from `source`.
fn drafted(text: &str, source: Option<u64>) -> ApprovedRule {
    ApprovedRule {
        question: "Which store?".to_owned(),
        source,
        text: text.to_owned(),
    }
}

/// Returns the command that approves `rule` for the project `project`.
fn approve(project: &str, rule: ApprovedRule) -> RuleCommand {
    RuleCommand::Approve {
        project: project.to_owned(),
        rule,
    }
}

impl Fixture {
    /// Runs a command about rules and returns what it printed or the error
    /// text.
    async fn rule(&self, command: RuleCommand) -> Result<String, String> {
        self.decision(DecisionCommand::Rule { command }).await
    }

    /// Files #1 of the project `acme` of `alice` and has an agent record a
    /// decision on it about each of `topics`.
    async fn decided(&self, topics: &[Option<Topic>]) {
        let store = SqliteStore::open(&self.file).await.expect("the file opens");
        let service = SyncService::new(
            Arc::new(store),
            Arc::new(SystemClock),
            Arc::new(OsEntropy),
            1,
            Arc::new(Notify::new()),
        );
        let alice = Account {
            github_id: ALICE,
            github_login: "alice".to_owned(),
        };
        let access = ProjectAccess {
            member: ALICE,
            project: ProjectId {
                key: ProjectKey::parse("acme").expect("a key"),
                owner: ALICE,
            },
        };
        let filed = serde_json::from_value(json!({
            "actor": { "github_id": ALICE, "github_login": "alice" }, "brief": "Goal",
            "milestone": 1, "title": "Pick a store", "repository": "acme/app",
        }))
        .expect("a task");
        let number = service
            .create_task_as_administrator(&access, &filed)
            .await
            .expect("the task is filed")
            .task
            .number;
        let claim = service
            .claim_task(&access, &alice, number, None, false, None)
            .await
            .expect("the task is claimed");
        for topic in topics {
            let decision = AgentDecision {
                choice: "SQLite".to_owned(),
                options: vec!["SQLite".to_owned(), "Files".to_owned()],
                reason: "One machine".to_owned(),
                subject: DecisionSubject::Question {
                    question: "Which store?".to_owned(),
                    topic: *topic,
                },
                undo: "Change the flag".to_owned(),
            };
            service
                .record_decision(&access, &alice, number, &claim.claim_id, (decision, None))
                .await
                .expect("the decision is recorded");
        }
    }

    /// Returns the `seq` of each decision `decision recorded` lists as JSON.
    async fn recorded(&self) -> Vec<u64> {
        let listed = self
            .json(operator::Action::Decision(DecisionCommand::Recorded {
                project: "acme".to_owned(),
            }))
            .await;

        listed
            .as_array()
            .expect("a list")
            .iter()
            .filter_map(|decision| decision["seq"].as_u64())
            .collect()
    }
}

/// Returns the `seq` that starts the first line of `printed`.
fn seq_of(printed: &str) -> u64 {
    printed
        .split('\t')
        .next()
        .and_then(|seq| seq.parse().ok())
        .expect("a seq")
}

#[tokio::test]
async fn a_rule_is_approved_from_a_recorded_decision_replaced_and_revoked() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;
    fixture.decided(&[None, Some(Topic::Merge)]).await;
    let list = || RuleCommand::List {
        project: "acme".to_owned(),
    };

    // Act
    let recorded = fixture
        .decision(DecisionCommand::Recorded {
            project: "acme".to_owned(),
        })
        .await
        .expect("the decisions are listed");
    let sources = fixture.recorded().await;
    let from_merge = fixture
        .rule(approve(
            "acme",
            drafted("SQLite,\nunless two write", Some(sources[0])),
        ))
        .await
        .expect("the rule is approved");
    let first = seq_of(&from_merge);
    let replaced = fixture
        .rule(RuleCommand::Replace {
            project: "acme".to_owned(),
            rule: drafted("Files", Some(sources[1])),
            seq: first,
        })
        .await
        .expect("the rule is replaced");
    let second = seq_of(&replaced);
    let listed = fixture.rule(list()).await;
    let json = fixture
        .json(operator::Action::Decision(DecisionCommand::Rule {
            command: list(),
        }))
        .await;
    let revoked = fixture
        .rule(RuleCommand::Revoke {
            project: "acme".to_owned(),
            seq: second,
        })
        .await;
    let none = fixture.rule(list()).await;

    // Assert
    let number = recorded.split('\t').nth(2).expect("the task of a decision");
    assert_eq!(
        recorded,
        format!(
            "{}\tagent\t{number}\tmerge\tWhich store?\tSQLite\n{}\tagent\t{number}\t-\tWhich \
             store?\tSQLite\n",
            sources[0], sources[1]
        )
    );
    assert_eq!(
        from_merge,
        format!(
            "{first}\talice\tWhich store?\tSQLite, unless two write\nstanding \
             decision\tmerge\tthe rule only guides agents; decision set acme merge TEXT answers \
             every question about merge\n"
        )
    );
    let line = format!("{second}\talice\tWhich store?\tFiles\n");
    assert_eq!(replaced, line);
    assert_eq!(listed, Ok(line));
    assert_eq!(json[0]["choice"], "Files");
    assert_eq!(revoked, Ok(String::new()));
    assert_eq!(none, Ok(String::new()));
}

#[tokio::test]
async fn a_refused_rule_command_names_its_reason() {
    // Arrange
    let fixture = Fixture::new();
    fixture.acme().await;
    let missing = Err("no project of a member has that key".to_owned());
    let beta = || "beta".to_owned();

    // Act
    let too_long = fixture
        .rule(approve("acme", drafted(&"x".repeat(301), None)))
        .await;
    let unknown_source = fixture
        .rule(approve("acme", drafted("Files", Some(9_999))))
        .await;
    let unknown_rule = fixture
        .rule(RuleCommand::Revoke {
            project: "acme".to_owned(),
            seq: 9_999,
        })
        .await;
    let elsewhere = [
        fixture.rule(approve("beta", drafted("Files", None))).await,
        fixture.rule(RuleCommand::List { project: beta() }).await,
        fixture
            .rule(RuleCommand::Revoke {
                project: beta(),
                seq: 1,
            })
            .await,
        fixture
            .decision(DecisionCommand::Recorded { project: beta() })
            .await,
    ];

    // Assert
    assert_eq!(too_long, Err("text must be 1 to 300 characters".to_owned()));
    assert_eq!(
        unknown_source,
        Err("source must name a decision of the project".to_owned())
    );
    assert_eq!(
        unknown_rule,
        Err("rule must name a live rule of the project".to_owned())
    );
    for outcome in elsewhere {
        assert_eq!(outcome, missing);
    }
}
