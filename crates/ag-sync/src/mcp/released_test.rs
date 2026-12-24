//! Work whose abandoned claim Sync released: where `project_context` and
//! `report_worker` offer it, what `claim_task` says of it, and what a session
//! that comes back with the old `claim_id` is told.

use ag_sync_types::limit::{CLAIM_WARNING_MS, CLAIM_WARNING_NOTICE_MS};
use serde_json::{Value, json};

use super::worker::report;
use super::{Fixture, TestResult, claim_id_of};
use crate::clock::Clock;
use crate::domain::claim::ReleaseStep;
use crate::domain::task::Staleness;
use crate::mcp::tool::tools;
use crate::service::DEFAULT_PLANNER_MODEL;
use crate::service::test_support::STALE_AFTER_MS;
use crate::store::Store;

/// The repository of the suite's tasks.
pub(super) const WIDGETS: &str = "octo/widgets";

/// What the row of a released task says of a claim `octocat` took at the
/// suite's start.
const QUIET: &str = "(released by Sync: octocat's claim was quiet since 2026-11-24T10:00:00Z)";

/// How the refusal of a call with the old `claim_id` of task 1 starts.
const LOST: &str = "Sync released the claim on #1 by itself at 2026-11-27T14:00:00Z, because it \
                    was quiet since 2026-11-24T10:00:00Z, so this call recorded nothing. ";

impl Fixture {
    /// Files the task `title` in [`WIDGETS`] with `extra` arguments, without
    /// a claim.
    pub(super) async fn file(&self, title: &str, extra: &Value) -> TestResult {
        let mut arguments = json!({
            "acceptance_criteria": ["It works"],
            "brief": "Goal",
            "claim": false,
            "human_input": { "level": "none" },
            "milestone": 1,
            "repository": WIDGETS,
            "title": title,
        });
        if let (Some(arguments), Some(extra)) = (arguments.as_object_mut(), extra.as_object()) {
            arguments.extend(extra.clone());
        }
        self.ok("create_task", arguments).await?;

        Ok(())
    }

    /// Claims task `number` as `octocat` and returns its `claim_id`.
    pub(super) async fn hold(&self, number: u64) -> TestResult<String> {
        let claimed = self.ok("claim_task", json!({ "number": number })).await?;

        claim_id_of(&claimed)
    }

    /// Lets the claims of the tasks `numbers`, taken now, stay quiet until
    /// Sync has warned of and released each.
    pub(super) async fn abandon(&self, numbers: &[u64]) -> TestResult {
        for (passes_ms, step) in [
            (STALE_AFTER_MS + CLAIM_WARNING_MS, ReleaseStep::Warn),
            (CLAIM_WARNING_NOTICE_MS, ReleaseStep::Release),
        ] {
            self.clock.advance(passes_ms);
            if step == ReleaseStep::Warn {
                self.clock.advance(1);
            }
            let staleness = Staleness {
                now_ms: self.clock.now_ms(),
                stale_after_ms: STALE_AFTER_MS,
            };
            for number in numbers {
                let taken = self
                    .store
                    .advance_claim_release(self.octocat.keyed(), *number, staleness)
                    .await
                    .map_err(|error| format!("{error:?}"))?;
                assert_eq!(taken, Some(step), "#{number}");
            }
        }

        Ok(())
    }

    /// Returns the text of the refusal of `tool` called as `octocat`.
    async fn refusal(&self, tool: &str, arguments: Value) -> TestResult<String> {
        let (refused, text) = self.call(&self.octocat, tool, arguments).await?;
        assert!(refused, "{tool} passed: {text}");

        Ok(text)
    }
}

/// Returns a fixture whose project lists [`WIDGETS`].
pub(super) async fn fixture() -> TestResult<Fixture> {
    let fixture = Fixture::new().await?;
    fixture
        .ok("edit_project_repositories", json!({ "add": [WIDGETS] }))
        .await?;

    Ok(fixture)
}

#[tokio::test]
async fn released_work_is_listed_and_offered_before_the_other_ready_tasks() -> TestResult {
    // Arrange: 1 is ready; 2, a checkpoint 3, the blocked 4, and 5, which
    // waits on 1, were released.
    let fixture = fixture().await?;
    fixture.file("Add export", &json!({})).await?;
    fixture.file("Add search", &json!({})).await?;
    fixture
        .file(
            "Plan the sync",
            &json!({ "acceptance_criteria": [], "kind": "checkpoint", "repository": WIDGETS }),
        )
        .await?;
    fixture.file("Buy the domain", &json!({})).await?;
    fixture
        .file("Announce it", &json!({ "depends_on": [1] }))
        .await?;
    for number in 2..=5 {
        fixture.hold(number).await?;
    }
    fixture
        .ok(
            "edit_task_links",
            json!({ "number": 2, "add": [{ "label": "branch", "target": "add-search" }] }),
        )
        .await?;
    fixture.abandon(&[2, 3, 4, 5]).await?;
    fixture
        .ok(
            "block_task",
            json!({ "number": 4, "reason": "The registrar answers" }),
        )
        .await?;

    // Act
    let context = fixture.ok("project_context", json!({})).await?;
    let reported = fixture
        .ok("report_worker", report("studio", "home", &json!({})))
        .await?;
    let release = fixture.hold(2).await?;
    fixture
        .ok(
            "release_task",
            json!({ "claim_id": release, "number": 2, "note": "I stop here" }),
        )
        .await?;
    let given_up = fixture.ok("project_context", json!({})).await?;

    // Assert
    assert!(
        context.contains(&format!(
            "\nWork to resume, started tasks whose abandoned claim Sync released: call claim_task \
             without takeover, from the top, before the tasks ready to take (2):\n#2 [unclaimed, \
             M1, {WIDGETS}] Add search {QUIET} (latest link branch: add-search)\n#3 [unclaimed, \
             checkpoint, M1, {WIDGETS}] Plan the sync {QUIET}\n\nReady to take"
        )),
        "{context}"
    );
    for (group, row) in [
        ("\nBlocked (1):\n#4 ", "Buy the domain"),
        (
            "\nWaiting on other tasks or milestones (1):\n#5 ",
            "Announce it",
        ),
    ] {
        let listed = context
            .split(group)
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .unwrap_or_default();
        assert!(listed.contains(row), "{context}");
        assert!(listed.ends_with(QUIET), "{listed}");
    }
    assert!(!context.contains("Ready to plan"), "{context}");
    assert!(reported.contains("Next task: #2 Add search"), "{reported}");
    let ready = given_up.split("Ready to take").nth(1).unwrap_or_default();
    assert!(ready.contains("\n#2 [unclaimed"), "{given_up}");
    assert!(
        given_up.contains(
            "before the tasks ready to take (1):
#3 "
        ),
        "{given_up}"
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_of_released_work_says_to_find_out_why_it_stopped() -> TestResult {
    // Arrange
    let fixture = fixture().await?;
    fixture.file("Add search", &json!({})).await?;
    fixture.hold(1).await?;
    fixture.abandon(&[1]).await?;

    // Act
    let (refused, claimed) = fixture
        .call(&fixture.hubot, "claim_task", json!({ "number": 1 }))
        .await?;

    // Assert
    assert!(!refused, "{claimed}");
    assert!(
        claimed.starts_with(
            "You hold #1 Add search.\nThis is started work: Sync released octocat's claim on it \
             at 2026-11-27T14:00:00Z, because it was quiet since 2026-11-24T10:00:00Z. Before you \
             go on, read its notes with get_task, its branch, and its pull request, and find out \
             why the work stopped. If it was stopped on purpose, or needs money or access, ask \
             your user, or call block_task with the reason. Otherwise continue that work instead \
             of starting it again.\n"
        ),
        "{claimed}"
    );

    Ok(())
}

#[tokio::test]
async fn a_late_session_claims_its_task_back_and_finishes_it() -> TestResult {
    // Arrange: the account's claim on 2 is as old and still held.
    let fixture = fixture().await?;
    fixture.file("Add search", &json!({})).await?;
    fixture.file("Add export", &json!({})).await?;
    let old = fixture.hold(1).await?;
    fixture.hold(2).await?;
    fixture.abandon(&[1]).await?;
    let finish = |claim_id: &str| {
        json!({
            "claim_id": claim_id,
            "criteria_met": [1],
            "number": 1,
            "summary": "Search works",
        })
    };

    // Act
    let note = json!({ "claim_id": old, "number": 1, "note": "Done" });
    let noted = fixture.refusal("add_note", note).await?;
    let finished = fixture.refusal("finish_task", finish(&old)).await?;
    let new = fixture.hold(1).await?;
    let done = fixture.ok("finish_task", finish(&new)).await?;

    // Assert
    let expected = format!(
        "{LOST}Nobody has claimed the task since: call claim_task number=1 without takeover, then \
         repeat this call with the new claim_id it answers."
    );
    assert_eq!(noted, expected);
    assert_eq!(finished, expected);
    assert!(done.contains("#1"), "{done}");

    Ok(())
}

#[tokio::test]
async fn a_late_session_leaves_a_task_alone_that_another_one_claimed() -> TestResult {
    // Arrange
    let fixture = fixture().await?;
    fixture.file("Add search", &json!({})).await?;
    let old = fixture.hold(1).await?;
    fixture.abandon(&[1]).await?;
    let late = || json!({ "claim_id": old, "number": 1, "note": "Done" });
    let claim = |session: Option<&str>| json!({ "number": 1, "session": session });

    // Act
    let (_, by_hubot) = fixture
        .call(&fixture.hubot, "claim_task", claim(Some("desk")))
        .await?;
    let named = fixture.refusal("add_note", late()).await?;
    let (_, taken_over) = fixture
        .call(
            &fixture.hubot,
            "claim_task",
            json!({ "number": 1, "takeover": true }),
        )
        .await?;
    let other = fixture.refusal("add_note", late()).await?;

    // Assert
    assert!(by_hubot.starts_with("You hold #1"), "{by_hubot}");
    assert_eq!(
        named,
        format!(
            "{LOST}hubot in session \"desk\" has claimed the task since. If you made that claim, \
             repeat this call with the claim_id it answered. Otherwise do not take the task over: \
             tell your user who holds it now."
        )
    );
    assert!(taken_over.contains("You took it over"), "{taken_over}");
    assert!(
        other.starts_with("That claim_id does not hold #1:"),
        "{other}"
    );

    Ok(())
}

#[test]
fn the_tools_that_offer_released_work_say_how_to_take_it() {
    // Arrange
    let tools = tools(DEFAULT_PLANNER_MODEL);
    let homes = [
        (
            "project_context",
            "Its \"Work to resume\" lists started tasks whose abandoned claim Sync released: \
             claim them, from the top and without takeover, before other tasks, and find out \
             first why the work stopped.",
        ),
        (
            "report_worker",
            "in each the bugs to fix first, then the work to resume, then the rest",
        ),
    ];

    for (name, rule) in homes {
        // Act
        let description = tools
            .iter()
            .find(|tool| tool.name == name)
            .and_then(|tool| tool.description.as_deref())
            .unwrap_or_default();

        // Assert
        assert!(description.contains(rule), "{name}: {description}");
    }
}
