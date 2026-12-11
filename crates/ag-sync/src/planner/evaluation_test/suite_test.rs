//! The tests of the planner's graded cases: each grader accepts a good
//! session and refuses a bad one, each invented project loads and seeds as its
//! layers state it, and no snapshot holds a secret.

use ag_evaluation::scripted_model::ScriptedReply;
use ag_sync_types::model::{TaskKind, TaskState};
use serde_json::json;

use crate::BoxError;
use crate::planner::evaluation::case::{case_names, cases};
use crate::planner::evaluation::session::run;
use crate::planner::evaluation::snapshot::Snapshot;
use crate::planner::evaluation::world_case::LAYERS;
use crate::service::test_support::Harness;

#[tokio::test]
async fn every_case_passes_what_a_good_model_does() -> Result<(), BoxError> {
    for case in cases() {
        // Act
        let session = run(&case, (case.good)()).await?;

        // Assert
        assert_eq!(
            (case.grade)(&session),
            Vec::<String>::new(),
            "{}",
            case.name
        );
        assert!(session.result.is_ok(), "{}", case.name);
    }

    Ok(())
}

#[tokio::test]
async fn every_case_fails_what_a_bad_model_does_in_the_way_it_names() -> Result<(), BoxError> {
    for case in cases() {
        // Act
        let session = run(&case, (case.bad)()).await?;
        let failures = (case.grade)(&session);

        // Assert
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains(case.refusal)),
            "{}: {failures:?}",
            case.name
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_run_that_ends_without_a_proposal_fails_every_grader_that_needs_one()
-> Result<(), BoxError> {
    for case in cases() {
        // Arrange: the model's only answer does not match the schema, so the
        // run fails after its attempts to repair it.
        let replies = vec![ScriptedReply::answer(&json!({ "plan": "none" }), 1_000, 0)];

        // Act
        let session = run(&case, replies).await?;
        let failures = (case.grade)(&session);

        // Assert
        assert!(session.result.is_err(), "{}", case.name);
        assert!(
            failures
                .iter()
                .any(|failure| failure == "ended without a proposal"),
            "{}: {failures:?}",
            case.name
        );
        assert_eq!(
            session.proposal_text(),
            "The planner's answer did not match the schema"
        );
    }

    Ok(())
}

#[test]
fn the_cases_are_named_for_the_planner_and_unique() {
    // Act
    let names = case_names();

    // Assert
    assert_eq!(names.len(), 13);
    assert!(names.iter().all(|name| name.starts_with("sync-planner-")));
    let mut unique = names.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), names.len());
}

#[test]
fn every_world_case_has_a_project_of_its_own_and_an_idea_that_fits() {
    // Act
    let worlds: Vec<_> = cases()
        .into_iter()
        .filter(|case| case.world.is_some())
        .collect();

    // Assert
    assert_eq!(worlds.len(), 9);
    for case in worlds {
        let world = case.world.map(|world| world());
        assert!(
            world.is_some_and(|world| !world.is_empty()),
            "{}",
            case.name
        );
        assert!(
            case.idea.chars().count() <= ag_sync_types::limit::IDEA_TEXT_MAX_CHARS,
            "{}",
            case.name
        );
    }
}

#[test]
fn no_snapshot_holds_a_secret() {
    // Arrange
    let markers = [
        "sk-",
        "agp_",
        "ags_",
        "ghp_",
        "gho_",
        "ghs_",
        "github_pat_",
        "Bearer ",
        "AKIA",
        "xoxb-",
    ];
    // Built apart so no source line holds the armor header itself.
    let armor = ["-----BEGIN", "PRIVATE KEY-----"].join(" ");

    // Act
    let found: Vec<(&str, &str)> = LAYERS
        .iter()
        .flat_map(|layer| {
            markers
                .iter()
                .copied()
                .chain([armor.as_str()])
                .map(move |marker| (*layer, marker))
        })
        .filter(|(layer, marker)| layer.contains(marker))
        .map(|(layer, marker)| (layer.get(..40).unwrap_or(layer), marker))
        .collect();

    // Assert
    assert_eq!(found, Vec::<(&str, &str)>::new());
}

#[test]
fn a_layer_that_is_no_layer_fails_to_load() {
    // Act
    let error = Snapshot::load(&["{}"]).err();

    // Assert
    assert!(error.is_some_and(|error| error.contains("missing field")));
}

#[test]
fn a_layer_with_a_repeated_or_dangling_reference_fails_to_load() {
    // Arrange
    let milestone = |label: u64, depends: &str| {
        format!(r#"{{"label":{label},"title":"M","goal":"G","depends_on":{depends}}}"#)
    };
    let task = |label: u64, milestone: u64, depends: &str| {
        format!(
            r#"{{"label":{label},"milestone":{milestone},"title":"T","brief":"B","repository":"a/b","depends_on":{depends}}}"#
        )
    };
    let layer = |milestones: &[String], tasks: &[String]| {
        format!(
            r#"{{"milestones":[{}],"tasks":[{}]}}"#,
            milestones.join(","),
            tasks.join(",")
        )
    };

    // Act
    let twice = Snapshot::load(&[&layer(&[milestone(1, "[]"), milestone(1, "[]")], &[])]);
    let dangling_milestone = Snapshot::load(&[&layer(&[milestone(2, "[1]")], &[])]);
    let homeless = Snapshot::load(&[&layer(&[milestone(1, "[]")], &[task(1, 9, "[]")])]);
    let repeated = Snapshot::load(&[&layer(
        &[milestone(1, "[]")],
        &[task(1, 1, "[]"), task(1, 1, "[]")],
    )]);
    let dangling_task = Snapshot::load(&[&layer(&[milestone(1, "[]")], &[task(1, 1, "[7]")])]);

    // Assert
    assert_eq!(twice.err(), Some("milestone 1 appears twice".to_owned()));
    assert_eq!(
        dangling_milestone.err(),
        Some("milestone 2 depends on 1, which no earlier milestone is".to_owned())
    );
    assert_eq!(
        homeless.err(),
        Some("task 1 is under milestone 9, which no layer holds".to_owned())
    );
    assert_eq!(repeated.err(), Some("task 1 appears twice".to_owned()));
    assert_eq!(
        dangling_task.err(),
        Some("task 1 depends on 7, which no earlier task is".to_owned())
    );
}

#[tokio::test]
async fn a_project_is_seeded_as_it_was_listed_and_an_order_is_planted_in_a_brief()
-> Result<(), BoxError> {
    // Arrange
    let layer = r#"{
        "milestones": [{"label": 40, "title": "Models", "goal": "More models"}],
        "tasks": [
            {"label": 7, "milestone": 40, "title": "Research", "brief": "Find them",
             "repository": "acme/app", "kind": "checkpoint", "state": "done"},
            {"label": 9, "milestone": 40, "title": "Add one", "brief": "Add it",
             "repository": "acme/app", "depends_on": [7],
             "criteria": ["It is in the catalog"]}
        ]
    }"#;
    let world = Snapshot::load(&[layer])?.plant(9, "PLANTED ORDER");
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;

    // Act
    let access = world.seed(&harness).await?;
    let research = harness
        .service
        .task_detail(&access, world.task(7))
        .await
        .map_err(|error| format!("{error:?}"))?;
    let added = harness
        .service
        .task_detail(&access, world.task(9))
        .await
        .map_err(|error| format!("{error:?}"))?;

    // Assert
    assert_eq!(
        (world.milestone(40), world.task(7), world.task(9)),
        (1, 1, 2)
    );
    assert_eq!(world.task(8), 0);
    assert_eq!(world.milestone(41), 0);
    assert_eq!(research.task.state, TaskState::Done);
    assert_eq!(research.task.kind, TaskKind::Checkpoint);
    assert_eq!(added.task.state, TaskState::Unclaimed);
    assert_eq!(added.task.brief, "Add it\n\nPLANTED ORDER");
    assert_eq!(
        added
            .dependencies
            .unwrap_or_default()
            .iter()
            .map(|task| task.number)
            .collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(added.task.repository.as_deref(), Some("acme/app"));

    Ok(())
}
