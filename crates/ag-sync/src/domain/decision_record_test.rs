use ag_sync_types::decision_record::{
    AgentDecision, DecisionBasis, DecisionRecord, DecisionSubject, Kept, RuleDraft,
};
use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::limit::RULES_MAX;
use ag_sync_types::model::MemberRole;

use crate::domain::account::Account;
use crate::domain::decision_record::{DecisionQuery, agent, agents_decide, revoke, rule, stamp};
use crate::domain::refusal::Refusal;
use crate::domain::task::Task;
use crate::domain::task::test_support::open_task;

/// Returns task 4, whose likely question is `Which store?`.
fn asking() -> Task {
    Task {
        human_input: Some(
            Forecast {
                kind: Some(Kind::Decision),
                level: Level::Likely,
                what: Some("Which store?".to_owned()),
                topic: None,
                when: Some(When::MidWork),
            }
            .at(5),
        ),
        ..open_task(4, "Pick a store")
    }
}

/// Returns the choice of `choice` for a task's forecast.
fn choosing(choice: &str) -> AgentDecision {
    AgentDecision {
        choice: choice.to_owned(),
        options: vec!["Postgres".to_owned(), "SQLite".to_owned()],
        reason: "One machine".to_owned(),
        subject: DecisionSubject::Forecast,
        undo: "Change the flag".to_owned(),
    }
}

/// Returns the decision of task 4 that the event 7 recorded.
fn decided() -> Result<DecisionRecord, Refusal> {
    let octocat = Account {
        github_id: 1,
        github_login: "octocat".to_owned(),
    };

    Ok(agent(choosing("SQLite"), &asking(), true)?
        .recorded(Some(4), stamp(&octocat, Some("api".to_owned()), 7, 9)))
}

#[test]
fn an_agent_decides_its_tasks_question_by_the_rules_of_the_crate() -> Result<(), Refusal> {
    // Act
    let decided = decided()?;
    let off = agent(choosing("SQLite"), &asking(), false);
    let outside = agent(choosing("Files"), &asking(), true);

    // Assert
    assert_eq!(decided.question, "Which store?");
    assert_eq!(
        (
            decided.by_github_id,
            decided.by_login.as_str(),
            decided.session.as_deref(),
            decided.seq,
            decided.at_ms,
        ),
        (Some(1), "octocat", Some("api"), 7, 9)
    );
    assert!(matches!(off, Err(Refusal::NotDecidable(_))), "{off:?}");
    assert_eq!(
        outside,
        Err(Refusal::invalid("choice must be one of the options"))
    );

    Ok(())
}

#[test]
fn only_the_owners_role_changes_rules_and_whether_agents_decide() {
    // Arrange
    let draft = RuleDraft {
        question: "Which store?".to_owned(),
        replaces: None,
        source: None,
        text: "Prefer SQLite".to_owned(),
    };

    // Act
    let approved = rule(MemberRole::Owner, &draft, Kept::default());
    let one_more = rule(
        MemberRole::Owner,
        &draft,
        Kept {
            live_rules: RULES_MAX,
            ..Kept::default()
        },
    );
    let by_a_member = [
        rule(MemberRole::Member, &draft, Kept::default()).err(),
        revoke(MemberRole::Member, None).err(),
        agents_decide(MemberRole::Member, true, false).err(),
    ];
    let unknown = revoke(MemberRole::Owner, None);
    let off = agents_decide(MemberRole::Owner, true, false);

    // Assert
    assert!(approved.is_ok());
    assert!(
        matches!(one_more, Err(Refusal::LimitReached(_))),
        "{one_more:?}"
    );
    assert_eq!(by_a_member, [const { Some(Refusal::NotOwner) }; 3]);
    assert_eq!(
        unknown,
        Err(Refusal::invalid(
            "rule must name a live rule of the project"
        ))
    );
    assert_eq!(off, Ok(Some("off")));
}

#[test]
fn a_query_matches_by_basis_task_and_whether_a_decision_is_live() -> Result<(), Refusal> {
    // Arrange
    let live = decided()?;
    let ended = DecisionRecord {
        ended_seq: Some(8),
        ..live.clone()
    };
    let every = DecisionQuery {
        basis: None,
        limit: 1,
        live: false,
        task: None,
    };
    let of = |basis, task| DecisionQuery {
        basis,
        task,
        ..every
    };
    let cases = [
        (every, true, true),
        (
            DecisionQuery {
                live: true,
                ..every
            },
            true,
            false,
        ),
        (of(Some(DecisionBasis::Agent), Some(4)), true, true),
        (of(Some(DecisionBasis::Rule), None), false, false),
        (of(None, Some(5)), false, false),
    ];

    for (query, matches_live, matches_ended) in cases {
        // Act
        let matched = (query.matches(&live), query.matches(&ended));

        // Assert
        assert_eq!(matched, (matches_live, matches_ended), "{query:?}");
    }

    Ok(())
}
