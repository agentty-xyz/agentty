//! A claim held on purpose: the date `add_note` marks it with, what every
//! reader sees until that date, and how a later note keeps or clears it.

use serde_json::{Value, json};

use super::{BOX_NOTICE, Fixture, MINUTE_MS, TestResult, claim_id_of};
use crate::body::SetStandingDecision;
use crate::service::test_support::actor;

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * MINUTE_MS;

/// The state of a claim marked held until 1 December.
const HELD: &str = "in_progress (held until 2026-12-01)";

/// Returns the arguments of a note on task 1 with the claim `claim_id`, which
/// passes `held_until` when it is given.
fn note(claim_id: &str, held_until: Option<&str>) -> Value {
    let mut arguments =
        json!({ "number": 1, "claim_id": claim_id, "note": "The stack waits for its review" });
    if let Some(held_until) = held_until {
        arguments["held_until"] = json!(held_until);
    }

    arguments
}

impl Fixture {
    /// Returns how many stale claims board health counts.
    async fn stale_claims(&self) -> TestResult<u64> {
        let context = self
            .service
            .context(self.octocat.keyed(), "octocat")
            .await
            .map_err(|error| format!("{error:?}"))?;

        Ok(context.health.stale_claims)
    }
}

#[tokio::test]
async fn a_held_claim_reads_held_and_is_not_stale_until_its_date_passes() -> TestResult {
    // Arrange: now is 2026-11-24T10:00:00Z, and the project allows taking
    // over another account's stale claim.
    let fixture = Fixture::new().await?;
    let claim_id = fixture.claimed("Add search").await?;
    fixture
        .service
        .set_decision(
            fixture.octocat.keyed(),
            "takeover",
            &SetStandingDecision {
                actor: actor(),
                text: "Agents may take over.".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let take = json!({ "number": 1, "takeover": true });

    // Act
    let marked = fixture
        .ok("add_note", note(&claim_id, Some("2026-12-01")))
        .await?;
    fixture.clock.advance(6 * DAY_MS);
    let context = fixture.ok("project_context", json!({})).await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let stale_while_held = fixture.stale_claims().await?;
    let refused = fixture
        .call(&fixture.hubot, "claim_task", take.clone())
        .await?;
    fixture.clock.advance(DAY_MS);
    let read_after = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let stale_after = fixture.stale_claims().await?;
    let taken = fixture.call(&fixture.hubot, "claim_task", take).await?;

    // Assert
    assert!(
        marked.contains("Its claim is marked held until 2026-12-01T00:00:00Z"),
        "{marked}"
    );
    assert!(context.contains("\nIn progress"), "{context}");
    assert!(context.contains(&format!("#1 [{HELD}, M1]")), "{context}");
    assert!(read.contains(&format!("\nState: {HELD}\n")), "{read}");
    assert!(
        read.contains(
            "    The stack waits for its review\n\x20   \n\x20   Held until 2026-12-01T00:00:00Z"
        ),
        "{read}"
    );
    assert_eq!(stale_while_held, 0);
    assert!(refused.0, "{refused:?}");
    assert!(
        refused.1.contains(
            "It is not stale and not your account's claim, so it cannot be taken over: its holder \
             marked it held on purpose until 2026-12-01."
        ),
        "{refused:?}"
    );
    assert!(read_after.contains("\nState: stale\n"), "{read_after}");
    assert_eq!(stale_after, 1);
    assert!(
        !taken.0 && taken.1.contains("You took it over from octocat"),
        "{taken:?}"
    );

    Ok(())
}

#[tokio::test]
async fn a_later_note_keeps_the_mark_and_an_empty_date_clears_it() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let claim_id = fixture.claimed("Add search").await?;
    let read = json!({ "number": 1 });

    // Act
    fixture
        .ok("add_note", note(&claim_id, Some("2026-12-01")))
        .await?;
    let kept = fixture.ok("add_note", note(&claim_id, None)).await?;
    let still_held = fixture.ok("get_task", read.clone()).await?;
    let cleared = fixture.ok("add_note", note(&claim_id, Some(""))).await?;
    let plain = fixture.ok("get_task", read.clone()).await?;
    fixture.clock.advance(DAY_MS);
    let quiet = fixture.ok("get_task", read).await?;

    // Assert
    assert!(!kept.contains("held"), "{kept}");
    assert!(
        still_held.contains(&format!("\nState: {HELD}\n")),
        "{still_held}"
    );
    assert!(
        cleared.contains("Its claim is no longer marked held"),
        "{cleared}"
    );
    assert!(plain.contains("\nState: in_progress\n"), "{plain}");
    assert!(plain.contains("No longer held on purpose"), "{plain}");
    assert!(quiet.contains("\nState: stale\n"), "{quiet}");

    Ok(())
}

#[tokio::test]
async fn a_mark_needs_the_live_claim_and_a_date_within_the_limit() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let claim_id = fixture.claimed("Add search").await?;
    let refused = [
        ("clm_guess", "2026-12-01", "That claim_id does not hold #1"),
        (&claim_id, "2026-12-25", "at most 30 days ahead"),
        (&claim_id, "2026-11-24", "must be in the future"),
        (&claim_id, "after the review", "must be a date"),
    ];

    for (claim_id, held_until, why) in refused {
        // Act
        let answer = fixture
            .call(
                &fixture.octocat,
                "add_note",
                note(claim_id, Some(held_until)),
            )
            .await?;

        // Assert
        assert!(answer.0 && answer.1.contains(why), "{answer:?}");
    }
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;
    assert!(read.contains("\nState: in_progress\n"), "{read}");
    assert!(!read.contains("note_added"), "{read}");

    Ok(())
}

#[tokio::test]
async fn a_held_research_task_time_box_still_passes() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let filed = fixture
        .ok(
            "create_task",
            json!({ "title": "Try the pool", "brief": "", "milestone": 1, "claim": true, "kind": "research", "human_input": { "level": "none" }, "research": { "hypothesis": "A pool halves the build", "signal": "Under ten minutes", "time_box_hours": 4 } }),
        )
        .await?;
    let claim_id = claim_id_of(&filed)?;

    // Act
    let marked = fixture
        .ok("add_note", note(&claim_id, Some("2026-12-01")))
        .await?;
    fixture.clock.advance(5 * 60 * MINUTE_MS);
    let after = fixture.ok("add_note", note(&claim_id, None)).await?;

    // Assert
    assert!(!marked.contains("Time box passed"), "{marked}");
    assert!(after.contains(BOX_NOTICE), "{after}");

    Ok(())
}
