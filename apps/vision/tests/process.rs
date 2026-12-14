//! The `agentty-vision` binary as a process, as a GitHub Actions job runs
//! it: against a fake GitHub server and the scripted model, it posts one
//! review as a comment or an approval, prints one on a dry run, skips a
//! draft, a fork, a moved head, and an already-reviewed head without
//! reaching the model, takes an empty input as unset, reports a failed
//! review, and refuses a model setting set only in part, with exit statuses,
//! annotations, and a step summary that carries no content or secret.

mod support;

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use serde_json::json;
use support::{
    FINDING, HEAD, KEY, MODEL, PullRequestState, TITLE, TOKEN, TestResult, Workspace, answer,
    github, marked_review, marked_review_by, posted_reviews, run,
};

#[tokio::test]
async fn an_opened_pull_request_gets_one_comment_and_a_content_free_summary() -> TestResult {
    // Arrange
    let (model, model_url) = ScriptedModel::serve(vec![
        ScriptedReply::tool_call("read_file", &json!({ "path": "src/login.rs" }), 10_000, 0),
        ScriptedReply::answer(&answer(), 12_000, 10_000),
    ])
    .await?;
    let github = github(PullRequestState::default()).await;
    let workspace = Workspace::new("opened")?;
    let environment = workspace.actions_environment(&github.uri(), &model_url);

    // Act
    let finished = run(&["review"], &environment, workspace.root()).await?;

    // Assert
    assert_eq!(finished.code, Some(0), "{}", finished.all());
    let posted = posted_reviews(&github).await?;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0]["event"], "COMMENT");
    assert_eq!(posted[0]["commit_id"], HEAD);
    let body = posted[0]["body"].as_str().unwrap_or_default();
    assert!(body.contains(FINDING), "{body}");
    assert!(
        body.ends_with(&format!("<!-- agentty-vision head {HEAD} -->")),
        "{body}"
    );
    assert_eq!(model.requests().len(), 2);
    assert!(
        finished
            .out
            .contains("::notice title=Agentty Vision::Review submitted."),
        "{}",
        finished.out
    );
    let summary = workspace.step_summary();
    assert!(
        summary.starts_with("## Agentty Vision: Review submitted\n"),
        "{summary}"
    );
    assert!(summary.contains("| 2 | 1: `read_file` 1 | $"), "{summary}");
    for content in [TITLE, FINDING, "login.rs"] {
        assert!(!summary.contains(content), "{summary}");
    }
    for secret in [TOKEN, KEY] {
        assert!(!finished.all().contains(secret), "{}", finished.all());
        assert!(!summary.contains(secret), "{summary}");
    }

    Ok(())
}

#[tokio::test]
async fn flags_name_the_pull_request_and_approve_it_when_asked() -> TestResult {
    // Arrange
    let (_model, model_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
    let github = github(PullRequestState::default()).await;
    let workspace = Workspace::new("opened")?;
    let environment = [
        ("GITHUB_TOKEN", TOKEN.to_owned()),
        ("VISION_API_KEY", KEY.to_owned()),
    ];
    let tree = workspace.path("tree");

    // Act
    let finished = run(
        &[
            "review",
            "--repository",
            "acme/app",
            "--pull-request",
            "7",
            "--tree",
            &tree,
            "--github-api-url",
            &github.uri(),
            "--model",
            MODEL,
            "--base-url",
            &model_url,
            "--approve",
        ],
        &environment,
        workspace.root(),
    )
    .await?;

    // Assert
    assert_eq!(finished.code, Some(0), "{}", finished.all());
    let posted = posted_reviews(&github).await?;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0]["event"], "APPROVE");
    assert!(
        finished
            .err
            .starts_with("Agentty Vision: Review submitted."),
        "{}",
        finished.err
    );
    assert_eq!(finished.out, "");

    Ok(())
}

#[tokio::test]
async fn a_dry_run_prints_the_review_and_posts_nothing() -> TestResult {
    // Arrange
    let (_model, model_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
    let github = github(PullRequestState::default()).await;
    let workspace = Workspace::new("opened")?;
    let environment = workspace.actions_environment(&github.uri(), &model_url);

    // Act
    let finished = run(&["review", "--dry-run"], &environment, workspace.root()).await?;

    // Assert
    assert_eq!(finished.code, Some(0), "{}", finished.all());
    assert_eq!(posted_reviews(&github).await?.len(), 0);
    assert!(finished.out.starts_with("## Review\n"), "{}", finished.out);
    assert!(finished.out.contains(FINDING), "{}", finished.out);
    assert!(
        workspace
            .step_summary()
            .starts_with("## Agentty Vision: Review printed\n")
    );

    Ok(())
}

#[tokio::test]
async fn a_draft_or_a_reviewed_head_gets_no_review_and_reaches_no_model() -> TestResult {
    for (state, title) in [
        (
            PullRequestState {
                draft: true,
                ..PullRequestState::default()
            },
            "Review skipped",
        ),
        (
            PullRequestState {
                reviews: vec![marked_review()],
                ..PullRequestState::default()
            },
            "Review already posted",
        ),
    ] {
        // Arrange
        let (model, model_url) =
            ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
        let github = github(state).await;
        let workspace = Workspace::new("opened")?;
        let environment = workspace.actions_environment(&github.uri(), &model_url);

        // Act
        let finished = run(&["review"], &environment, workspace.root()).await?;

        // Assert
        assert_eq!(finished.code, Some(0), "{}", finished.all());
        assert_eq!(posted_reviews(&github).await?.len(), 0);
        assert_eq!(model.requests().len(), 0);
        let notice = format!("::notice title=Agentty Vision::{title}.");
        assert!(finished.out.contains(&notice), "{}", finished.out);
        assert!(
            finished.out.contains("No code was sent to a model."),
            "{}",
            finished.out
        );
    }

    Ok(())
}

#[tokio::test]
async fn an_oversized_diff_or_an_action_not_asked_for_gets_no_review() -> TestResult {
    for (action, arguments, expected) in [
        (
            "opened",
            vec!["review", "--max-diff-bytes", "10"],
            "Review skipped. The diff is",
        ),
        ("synchronize", vec!["review"], "Review not requested."),
    ] {
        // Arrange
        let (model, model_url) =
            ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
        let github = github(PullRequestState::default()).await;
        let workspace = Workspace::new(action)?;
        let environment = workspace.actions_environment(&github.uri(), &model_url);

        // Act
        let finished = run(&arguments, &environment, workspace.root()).await?;

        // Assert
        assert_eq!(finished.code, Some(0), "{}", finished.all());
        assert_eq!(model.requests().len(), 0);
        assert!(finished.out.contains(expected), "{}", finished.out);
    }

    Ok(())
}

#[tokio::test]
async fn a_review_the_model_cannot_finish_fails_the_job() -> TestResult {
    // Arrange
    let (_model, model_url) =
        ScriptedModel::serve(vec![ScriptedReply::error(400, "the request is invalid")]).await?;
    let github = github(PullRequestState::default()).await;
    let workspace = Workspace::new("opened")?;
    let environment = workspace.actions_environment(&github.uri(), &model_url);

    // Act
    let finished = run(&["review"], &environment, workspace.root()).await?;

    // Assert
    assert_eq!(finished.code, Some(1), "{}", finished.all());
    assert_eq!(posted_reviews(&github).await?.len(), 0);
    assert!(
        finished
            .out
            .contains("::error title=Agentty Vision::Review failed. The model request failed."),
        "{}",
        finished.out
    );
    let summary = workspace.step_summary();
    assert!(
        summary.starts_with("## Agentty Vision: Review failed\n"),
        "{summary}"
    );
    assert!(summary.contains("| Model turns |"), "{summary}");
    for secret in [TOKEN, KEY] {
        assert!(!finished.all().contains(secret), "{}", finished.all());
        assert!(!summary.contains(secret), "{summary}");
    }

    Ok(())
}

#[tokio::test]
async fn a_token_github_refuses_fails_the_job_without_quoting_a_secret() -> TestResult {
    // Arrange
    let (model, model_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
    let github = github(PullRequestState {
        refused: Some(401),
        ..PullRequestState::default()
    })
    .await;
    let workspace = Workspace::new("opened")?;
    let environment = workspace.actions_environment(&github.uri(), &model_url);

    // Act
    let finished = run(&["review"], &environment, workspace.root()).await?;

    // Assert
    assert_eq!(finished.code, Some(1), "{}", finished.all());
    assert_eq!(model.requests().len(), 0);
    assert!(
        finished
            .out
            .contains("::error title=Agentty Vision::Review failed. A GitHub request failed"),
        "{}",
        finished.out
    );
    let summary = workspace.step_summary();
    for secret in [TOKEN, KEY] {
        assert!(!finished.all().contains(secret), "{}", finished.all());
        assert!(!summary.contains(secret), "{summary}");
    }

    Ok(())
}

#[tokio::test]
async fn the_approve_variable_approves_only_when_it_is_true() -> TestResult {
    for (approve, event) in [
        ("true", "APPROVE"),
        ("false", "COMMENT"),
        ("0", "COMMENT"),
        ("", "COMMENT"),
    ] {
        // Arrange
        let (_model, model_url) =
            ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
        let github = github(PullRequestState::default()).await;
        let workspace = Workspace::new("opened")?;
        let mut environment = workspace.actions_environment(&github.uri(), &model_url);
        environment.push(("VISION_APPROVE", approve.to_owned()));

        // Act
        let finished = run(&["review"], &environment, workspace.root()).await?;

        // Assert
        assert_eq!(finished.code, Some(0), "{approve}: {}", finished.all());
        let posted = posted_reviews(&github).await?;
        assert_eq!(posted.len(), 1, "{approve}");
        assert_eq!(posted[0]["event"], event, "{approve}");
    }

    Ok(())
}

#[tokio::test]
async fn a_rerun_finds_the_review_of_the_login_it_names() -> TestResult {
    // Arrange
    let (model, model_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
    let github = github(PullRequestState {
        reviews: vec![marked_review_by("vision-bot")],
        ..PullRequestState::default()
    })
    .await;
    let workspace = Workspace::new("opened")?;
    let mut environment = workspace.actions_environment(&github.uri(), &model_url);
    environment.push(("VISION_REVIEWER", "vision-bot".to_owned()));

    // Act
    let finished = run(&["review"], &environment, workspace.root()).await?;

    // Assert
    assert_eq!(finished.code, Some(0), "{}", finished.all());
    assert_eq!(posted_reviews(&github).await?.len(), 0);
    assert_eq!(model.requests().len(), 0);
    assert!(
        finished
            .out
            .contains("::notice title=Agentty Vision::Review already posted."),
        "{}",
        finished.out
    );

    Ok(())
}

#[tokio::test]
async fn empty_inputs_take_their_defaults_and_a_fork_needs_no_key() -> TestResult {
    for (state, expected, code) in [
        (
            PullRequestState {
                fork: true,
                ..PullRequestState::default()
            },
            "::notice title=Agentty Vision::Review skipped. Agentty Vision does not review pull \
             requests from forks.",
            0,
        ),
        (
            PullRequestState {
                reviews: vec![marked_review()],
                ..PullRequestState::default()
            },
            "::notice title=Agentty Vision::Review already posted.",
            0,
        ),
        (
            PullRequestState::default(),
            "agentty-vision: VISION_MODEL needs VISION_API_KEY",
            2,
        ),
    ] {
        // Arrange
        let (model, model_url) =
            ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
        let github = github(state).await;
        let workspace = Workspace::new("opened")?;
        let mut environment = workspace.actions_environment(&github.uri(), &model_url);
        environment.retain(|(name, _)| *name != "VISION_API_KEY");
        for name in [
            "VISION_ACTIONS",
            "VISION_API_KEY",
            "VISION_APPROVE",
            "VISION_COST_LIMIT",
            "VISION_CONTEXT_TOKENS",
            "VISION_HEAD_SHA",
            "VISION_MAX_DIFF_BYTES",
            "VISION_MAX_TURNS",
            "VISION_NOTICE",
            "VISION_REVIEWER",
            "VISION_TIME_LIMIT",
        ] {
            environment.push((name, String::new()));
        }

        // Act
        let finished = run(&["review"], &environment, workspace.root()).await?;

        // Assert
        assert_eq!(finished.code, Some(code), "{}", finished.all());
        assert!(finished.all().contains(expected), "{}", finished.all());
        assert_eq!(posted_reviews(&github).await?.len(), 0);
        assert_eq!(model.requests().len(), 0);
    }

    Ok(())
}

#[tokio::test]
async fn a_pull_request_that_moved_past_the_checkout_gets_no_review() -> TestResult {
    // Arrange
    let (model, model_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)]).await?;
    let github = github(PullRequestState::default()).await;
    let workspace = Workspace::at("opened", &"f".repeat(40))?;
    let environment = workspace.actions_environment(&github.uri(), &model_url);

    // Act
    let finished = run(&["review"], &environment, workspace.root()).await?;

    // Assert
    assert_eq!(finished.code, Some(0), "{}", finished.all());
    assert_eq!(posted_reviews(&github).await?.len(), 0);
    assert_eq!(model.requests().len(), 0);
    assert!(
        finished
            .out
            .contains("the pull request has a newer head commit."),
        "{}",
        finished.out
    );

    Ok(())
}

#[tokio::test]
async fn a_model_setting_set_only_in_part_refuses_to_start() -> TestResult {
    // Arrange
    let github = github(PullRequestState::default()).await;
    let workspace = Workspace::new("opened")?;
    let mut environment = workspace.actions_environment(&github.uri(), "http://127.0.0.1:9");
    environment.retain(|(name, _)| *name != "VISION_MODEL");

    // Act
    let finished = run(&["review"], &environment, workspace.root()).await?;

    // Assert
    assert_eq!(finished.code, Some(2), "{}", finished.all());
    assert_eq!(
        finished.err,
        "agentty-vision: VISION_MODEL is not set: set it to the provider/model that reviews\n"
    );
    assert_eq!(
        github.received_requests().await.unwrap_or_default().len(),
        0
    );
    assert_eq!(workspace.step_summary(), "");

    Ok(())
}
