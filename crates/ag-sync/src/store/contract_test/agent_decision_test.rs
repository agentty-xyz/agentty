//! What an agent's decisions change around them: which questions still wait on
//! a person, and which decisions a project's context lists.

use ag_sync_types::decision_record::DecisionSubject;
use ag_sync_types::human_input::{Kind, Level, Topic};

use super::human_input_test::task_with;
use super::recorded_decision_test::{
    approve, asking, choosing, decidable, decide, hold, own, refused, rule, settle,
};
use super::support_test::{OWNER, STRANGER, TestResult, at, claim, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::decision_record::{RecentDecisions, RecentQuery};
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::Refusal;
use crate::service::test_support::{hubot, octocat};
use crate::store::{NewTask, Store};

/// Returns how many tasks of the first project wait on a person, as the
/// project's list counts them.
async fn waiting(store: &dyn Store) -> TestResult<u64> {
    Ok(store.list_projects(OWNER, at(10)).await?[0]
        .counts
        .owner_queue)
}

pub(crate) async fn only_a_question_that_needs_a_person_waits_where_agents_decide(
    store: &dyn Store,
) -> TestResult {
    // Arrange: two questions an agent may decide and three it may not.
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    for forecast in [
        asking(Level::Certain, Kind::Approval, Some(Topic::Merge)),
        asking(Level::Likely, Kind::Access, None),
        asking(Level::Certain, Kind::Decision, Some(Topic::Spending)),
        asking(Level::Required, Kind::Decision, None),
    ] {
        store
            .create_task(&key()?, task_with("Ask", &forecast)?)
            .await?;
    }
    let switch = |on: bool| async move {
        store
            .set_agents_decide(&key()?, on, &octocat(), TEST_NOW_MS)
            .await
    };

    // Act
    let deciding = waiting(store).await?;
    settle(store, 1, 10).await?;
    let settled = waiting(store).await?;
    switch(false).await?;
    let asking_all = waiting(store).await?;
    switch(true).await?;
    let deciding_again = waiting(store).await?;

    // Assert
    assert_eq!((deciding, settled), (3, 3), "only a person's questions");
    assert_eq!(asking_all, 4, "all but the one an agent settled");
    assert_eq!(deciding_again, 3);

    Ok(())
}

pub(crate) async fn recent_decisions_are_the_live_ones_of_agents_by_the_tasks_creator(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1 and #2 are octocat's, #3 is hubot's; a rule is no agent's.
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    hold(store, 2, &decidable()).await?;
    let of_hubot = NewTask {
        creator: hubot(),
        ..task_with("Name the port", &decidable())?
    };
    store.create_task(&key()?, of_hubot).await?;
    store
        .claim_task(&key()?, 3, claim(octocat(), "clm_3", at(0), false)?)
        .await?;
    approve(store, rule("Prefer SQLite"), 1).await?;
    let old = decide(store, 1, choosing("SQLite", own()), 10).await?;
    settle(store, 2, 20).await?;
    let replacing = decide(
        store,
        2,
        choosing("Postgres", DecisionSubject::Forecast),
        30,
    )
    .await?;
    let theirs = decide(store, 3, choosing("SQLite", own()), 40).await?;
    let recent = |creator: Option<&'static str>, limit: usize, offset_ms: u64| async move {
        let query = RecentQuery {
            creator,
            limit,
            since_ms: TEST_NOW_MS + offset_ms,
        };
        let project = key()?;

        store.recent_agent_decisions(&project, query).await
    };
    let seen = |found: &RecentDecisions| {
        let seqs: Vec<u64> = found.listed.iter().map(|row| row.decision.seq).collect();

        (seqs, found.total)
    };

    // Act
    let all = recent(None, 50, 0).await?;
    let latest = recent(None, 1, 0).await?;
    let since = recent(None, 50, 30).await?;
    let own_tasks = recent(Some("OctoCat"), 50, 0).await?;
    let nobody = recent(Some("ghost"), 50, 0).await?;
    let stranger = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let hidden = store
        .recent_agent_decisions(
            &stranger,
            RecentQuery {
                creator: None,
                limit: 1,
                since_ms: 0,
            },
        )
        .await;

    // Assert
    assert_eq!(
        seen(&all),
        (vec![theirs.seq, replacing.seq, old.seq], 3),
        "no rule and no decision that was replaced"
    );
    assert_eq!(
        (all.listed[0].number, all.listed[0].title.as_str()),
        (3, "Name the port")
    );
    assert_eq!(all.listed[0].decision, theirs);
    assert_eq!(seen(&latest), (vec![theirs.seq], 3));
    assert_eq!(seen(&since), (vec![theirs.seq, replacing.seq], 2));
    assert_eq!(seen(&own_tasks), (vec![replacing.seq, old.seq], 2));
    assert_eq!(nobody, RecentDecisions::default());
    assert!(refused(&hidden, &Refusal::ProjectNotFound));

    Ok(())
}
