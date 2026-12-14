//! One review over a fake GitHub host and the scripted model: what it posts
//! and as which event, each skip, the early return on a reviewed head, the
//! dry run, the retries of GitHub requests, and every failure.

use std::fs;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use ag_vision::agent::{Failure, ReviewAgent};
use ag_vision::github::{
    Author, Diff, GithubError, MockPullRequestHost, PostedReview, PullRequest, PullRequestRef,
    ReviewEvent,
};
use ag_vision::model::ModelChoice;
use ag_vision::render::{HeadSha, has_head_marker};
use ag_vision::report::{Notice, Skip};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Ended, Figures, Limits, Reviewer};

/// A change to the pull request and the skip it causes.
type SkipCase = (fn(&mut PullRequest), Skip);

/// The head commit every fake pull request has.
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
/// The login reviews post as.
const LOGIN: &str = "github-actions[bot]";
/// A diff of one changed line.
const DIFF: &str = "diff --git a/src/lib.rs b/src/lib.rs\n+fn login() {}\n";

fn pull_request() -> PullRequestRef {
    PullRequestRef {
        number: 7,
        owner: "acme".to_owned(),
        repository: "app".to_owned(),
    }
}

fn head() -> HeadSha {
    HeadSha::parse(HEAD).expect("a commit hash")
}

/// An open pull request a person opened from the base repository.
fn details() -> PullRequest {
    PullRequest {
        author: Some(Author {
            bot: false,
            login: "octocat".to_owned(),
        }),
        description: "Adds a login function.".to_owned(),
        draft: false,
        from_fork: false,
        head_sha: head(),
        open: true,
        title: "Add login".to_owned(),
    }
}

fn posted(id: u64) -> PostedReview {
    PostedReview {
        id,
        url: format!("https://github.com/acme/app/pull/7#pullrequestreview-{id}"),
    }
}

fn limits() -> Limits {
    Limits {
        context_tokens: NonZeroU64::new(128_000).expect("a nonzero budget"),
        cost_micro_usd: 250_000,
        max_diff_bytes: 1_048_576,
        max_model_turns: NonZeroU32::new(8).expect("a nonzero limit"),
        wall_time: Duration::from_secs(60),
    }
}

fn answer() -> Value {
    json!({
        "impact": ["Adds a login function."],
        "findings": [{
            "severity": "medium",
            "file": "src/lib.rs",
            "start_line": 1,
            "end_line": null,
            "text": "The login function does nothing yet."
        }]
    })
}

/// A checked-out head commit with one source file.
fn tree() -> TempDir {
    let directory = TempDir::new().expect("a temporary directory");
    fs::create_dir(directory.path().join("src")).expect("the source directory");
    fs::write(directory.path().join("src/lib.rs"), "fn login() {}\n").expect("the source file");

    directory
}

/// The agent on a priced model the scripted server at `base_url` stands
/// in for.
fn agent(base_url: &str) -> ReviewAgent {
    "muse/muse-spark-1.3-contributor"
        .parse::<ModelChoice>()
        .expect("a valid choice")
        .agent(Some("example-key"), Some(base_url))
        .expect("a valid agent")
}

/// No agent: a run that builds one fails its test.
fn unused_agent() -> Option<ReviewAgent> {
    None
}

/// The instant a rate limit's reset is measured from.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

/// A review and the agent it builds once the pull request gets one.
struct Run<'run> {
    agent: Option<ReviewAgent>,
    reviewer: Reviewer<'run>,
}

impl Run<'_> {
    /// Reviews `pull_request`; building the agent when there is none fails
    /// the test.
    async fn review(self, pull_request: &PullRequestRef) -> Ended {
        let agent = self.agent;
        self.reviewer
            .review(pull_request, || {
                agent.ok_or_else(|| "the run built an agent it does not need".into())
            })
            .await
            .expect("the run should need no agent it lacks")
    }
}

fn reviewer<'run>(
    agent: impl Into<Option<ReviewAgent>>,
    github: &'run MockPullRequestHost,
    tree: &'run Path,
) -> Run<'run> {
    Run {
        agent: agent.into(),
        reviewer: Reviewer {
            approve: false,
            dry_run: false,
            github,
            head: None,
            limits: limits(),
            login: LOGIN,
            notice: None,
            now,
            tree,
        },
    }
}

/// A host that serves the pull request, finds no earlier review, and
/// serves `diff`.
fn host_serving(diff: Diff) -> MockPullRequestHost {
    let mut github = MockPullRequestHost::new();
    github
        .expect_pull_request()
        .times(1)
        .returning(|_| Ok(details()));
    github
        .expect_marked_review()
        .withf(|_, head, login| head.as_str() == HEAD && login == LOGIN)
        .times(1)
        .returning(|_, _, _| Ok(None));
    github
        .expect_diff()
        .times(1)
        .returning(move |_| Ok(diff.clone()));

    github
}

/// Returns the detail, the failure, and the figures of a failed run.
fn failed(ended: Ended) -> (String, Failure, Option<Figures>) {
    match ended {
        Ended::Failed {
            detail,
            failure,
            figures,
        } => Some((detail, failure, figures)),
        _ => None,
    }
    .expect("the review should fail")
}

fn refused(status: u16) -> GithubError {
    GithubError::Refused {
        request: "read the pull request",
        status,
    }
}

#[tokio::test]
async fn posts_the_review_as_a_comment_with_the_runs_figures() {
    // Arrange
    let (model, base_url) = ScriptedModel::serve(vec![
        ScriptedReply::tool_call("read_file", &json!({ "path": "src/lib.rs" }), 10_000, 0),
        ScriptedReply::answer(&answer(), 12_000, 10_000),
    ])
    .await
    .expect("the loopback port should bind");
    let agent = agent(&base_url);
    let tree = tree();
    let mut github = host_serving(Diff::Text(DIFF.to_owned()));
    github
        .expect_post_review()
        .withf(|_, head, body, event| {
            head.as_str() == HEAD
                && body.starts_with("## Review")
                && body.contains("The login function does nothing yet.")
                && *event == ReviewEvent::Comment
        })
        .times(1)
        .returning(|_, _, _, _| Ok(posted(11)));

    // Act
    let ended = reviewer(agent, &github, tree.path())
        .review(&pull_request())
        .await;

    // Assert
    let (figures, review) = match ended {
        Ended::Submitted { figures, review } => Some((figures, review)),
        _ => None,
    }
    .expect("the review should be submitted");
    assert_eq!(review, posted(11));
    assert_eq!(figures.model_turns, 2);
    assert_eq!(figures.tool_calls.get("read_file"), Some(&1));
    assert!(figures.cost_micro_usd.is_some_and(|cost| cost > 0));
    let requests = model.requests();
    let prompt = requests[0].to_string();
    assert!(prompt.contains("Add login"), "{prompt}");
    assert!(prompt.contains("+fn login() {}"), "{prompt}");
}

#[tokio::test]
async fn approves_with_the_notice_when_asked() {
    // Arrange
    let (_model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)])
            .await
            .expect("the loopback port should bind");
    let agent = agent(&base_url);
    let tree = tree();
    let notice = Notice::new("Notice", "Prompts may train the provider's models.");
    let mut github = host_serving(Diff::Text(DIFF.to_owned()));
    github
        .expect_post_review()
        .withf(|_, _, body, event| {
            body.starts_with("**Notice:** Prompts may train") && *event == ReviewEvent::Approve
        })
        .times(1)
        .returning(|_, _, _, _| Ok(posted(12)));
    let mut reviewer = reviewer(agent, &github, tree.path());
    reviewer.reviewer.approve = true;
    reviewer.reviewer.notice = Some(&notice);

    // Act
    let ended = reviewer.review(&pull_request()).await;

    // Assert
    assert!(
        matches!(ended, Ended::Submitted { ref review, .. } if *review == posted(12)),
        "{ended:?}"
    );
}

#[tokio::test]
async fn a_dry_run_prints_the_marked_body_and_posts_nothing() {
    // Arrange
    let (_model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)])
            .await
            .expect("the loopback port should bind");
    let agent = agent(&base_url);
    let tree = tree();
    let mut github = host_serving(Diff::Text(DIFF.to_owned()));
    github.expect_post_review().times(0);
    let mut reviewer = reviewer(agent, &github, tree.path());
    reviewer.reviewer.dry_run = true;

    // Act
    let ended = reviewer.review(&pull_request()).await;

    // Assert
    let (body, figures) = match ended {
        Ended::Printed { body, figures } => Some((body, figures)),
        _ => None,
    }
    .expect("the review should be printed");
    assert!(body.starts_with("## Review"), "{body}");
    assert!(has_head_marker(&body, &head()), "{body}");
    assert_eq!(figures.model_turns, 1);
}

#[tokio::test]
async fn skips_a_closed_bot_draft_or_fork_pull_request_before_reading_more() {
    let cases: [SkipCase; 4] = [
        (|details| details.open = false, Skip::Closed),
        (
            |details| {
                details.author = Some(Author {
                    bot: true,
                    login: "dependabot[bot]".to_owned(),
                });
            },
            Skip::BotAuthor,
        ),
        (|details| details.draft = true, Skip::Draft),
        (|details| details.from_fork = true, Skip::Fork),
    ];
    for (change, expected) in cases {
        // Arrange
        let agent = unused_agent();
        let tree = tree();
        let mut github = MockPullRequestHost::new();
        github.expect_pull_request().times(1).returning(move |_| {
            let mut details = details();
            change(&mut details);
            Ok(details)
        });
        github.expect_marked_review().times(0);
        github.expect_diff().times(0);

        // Act
        let ended = reviewer(agent, &github, tree.path())
            .review(&pull_request())
            .await;

        // Assert
        assert!(
            matches!(ended, Ended::Skipped(skip) if skip == expected),
            "{ended:?}"
        );
    }
}

#[tokio::test]
async fn reviews_a_pull_request_whose_author_is_gone() {
    // Arrange
    let agent = unused_agent();
    let tree = tree();
    let mut github = MockPullRequestHost::new();
    github.expect_pull_request().times(1).returning(|_| {
        Ok(PullRequest {
            author: None,
            ..details()
        })
    });
    github
        .expect_marked_review()
        .times(1)
        .returning(|_, _, _| Ok(Some(posted(3))));

    // Act
    let ended = reviewer(agent, &github, tree.path())
        .review(&pull_request())
        .await;

    // Assert
    assert!(
        matches!(ended, Ended::AlreadyReviewed(ref review) if *review == posted(3)),
        "{ended:?}"
    );
}

#[tokio::test]
async fn returns_early_when_this_login_already_reviewed_the_head() {
    // Arrange
    let agent = unused_agent();
    let tree = tree();
    let mut github = MockPullRequestHost::new();
    github
        .expect_pull_request()
        .times(1)
        .returning(|_| Ok(details()));
    github
        .expect_marked_review()
        .withf(|pull_request_ref, head, login| {
            *pull_request_ref == pull_request() && head.as_str() == HEAD && login == LOGIN
        })
        .times(1)
        .returning(|_, _, _| Ok(Some(posted(4))));
    github.expect_diff().times(0);
    let checked_out = head();
    let mut run = reviewer(agent, &github, tree.path());
    run.reviewer.head = Some(&checked_out);

    // Act
    let ended = run.review(&pull_request()).await;

    // Assert
    assert!(
        matches!(ended, Ended::AlreadyReviewed(ref review) if *review == posted(4)),
        "{ended:?}"
    );
}

#[tokio::test]
async fn a_head_that_moved_past_the_checked_out_commit_gets_no_review() {
    // Arrange
    let agent = unused_agent();
    let tree = tree();
    let mut github = MockPullRequestHost::new();
    github
        .expect_pull_request()
        .times(1)
        .returning(|_| Ok(details()));
    github.expect_marked_review().times(0);
    github.expect_diff().times(0);
    let checked_out = HeadSha::parse(&"f".repeat(40)).expect("a commit hash");
    let mut run = reviewer(agent, &github, tree.path());
    run.reviewer.head = Some(&checked_out);

    // Act
    let ended = run.review(&pull_request()).await;

    // Assert
    assert!(matches!(ended, Ended::Moved), "{ended:?}");
}

#[tokio::test]
async fn a_review_whose_agent_cannot_be_built_is_refused() {
    // Arrange
    let tree = tree();
    let mut github = host_serving(Diff::Text(DIFF.to_owned()));
    github.expect_post_review().times(0);
    let run = reviewer(None, &github, tree.path());

    // Act
    let refused = run
        .reviewer
        .review(&pull_request(), || Err("VISION_API_KEY is not set".into()))
        .await;

    // Assert
    let error = refused.err().map(|error| error.to_string());
    assert_eq!(error.as_deref(), Some("VISION_API_KEY is not set"));
}

#[tokio::test]
async fn skips_a_diff_github_does_not_render_or_over_the_limit() {
    for (diff, expected) in [
        (Diff::TooLarge, Skip::DiffNotRendered),
        (
            Diff::Text("+".repeat(2_000)),
            Skip::DiffTooLarge {
                bytes: 2_000,
                limit: 1_024,
            },
        ),
    ] {
        // Arrange
        let agent = unused_agent();
        let tree = tree();
        let github = host_serving(diff);
        let mut reviewer = reviewer(agent, &github, tree.path());
        reviewer.reviewer.limits.max_diff_bytes = 1_024;

        // Act
        let ended = reviewer.review(&pull_request()).await;

        // Assert
        assert!(
            matches!(ended, Ended::Skipped(skip) if skip == expected),
            "{ended:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn tries_a_read_again_after_a_failure_that_may_pass() {
    // Arrange
    let agent = unused_agent();
    let tree = tree();
    let mut github = MockPullRequestHost::new();
    let mut calls = 0;
    github.expect_pull_request().times(3).returning(move |_| {
        calls += 1;
        match calls {
            1 => Err(refused(502)),
            2 => Err(GithubError::RateLimited {
                request: "read the pull request",
                resets_at: None,
                retry_after: Some(Duration::from_secs(5)),
                status: 429,
            }),
            _ => Ok(PullRequest {
                draft: true,
                ..details()
            }),
        }
    });

    // Act
    let ended = reviewer(agent, &github, tree.path())
        .review(&pull_request())
        .await;

    // Assert
    assert!(matches!(ended, Ended::Skipped(Skip::Draft)), "{ended:?}");
}

#[tokio::test(start_paused = true)]
async fn fails_when_a_read_keeps_failing_is_refused_or_asks_for_a_long_wait() {
    let cases: [(fn() -> GithubError, usize); 3] = [
        (|| refused(503), 3),
        (|| refused(404), 1),
        (
            || GithubError::RateLimited {
                request: "read the pull request",
                resets_at: None,
                retry_after: Some(Duration::from_hours(1)),
                status: 403,
            },
            1,
        ),
    ];
    for (error, attempts) in cases {
        // Arrange
        let agent = unused_agent();
        let tree = tree();
        let mut github = MockPullRequestHost::new();
        github
            .expect_pull_request()
            .times(attempts)
            .returning(move |_| Err(error()));

        // Act
        let ended = reviewer(agent, &github, tree.path())
            .review(&pull_request())
            .await;

        // Assert
        let (detail, failure, figures) = failed(ended);
        assert_eq!(failure, Failure::Github);
        assert_eq!(figures, None);
        assert!(detail.contains("read the pull request"), "{detail}");
    }
}

#[tokio::test(start_paused = true)]
async fn waits_for_a_rate_limit_window_that_resets_soon_by_the_clock() {
    for (reset_in, attempts, waited) in [
        (Duration::from_secs(30), 2, Duration::from_secs(30)),
        (Duration::from_mins(10), 1, Duration::ZERO),
    ] {
        // Arrange
        let agent = unused_agent();
        let tree = tree();
        let mut github = MockPullRequestHost::new();
        let mut calls = 0;
        github
            .expect_pull_request()
            .times(attempts)
            .returning(move |_| {
                calls += 1;
                if calls == 1 {
                    Err(GithubError::RateLimited {
                        request: "read the pull request",
                        resets_at: Some(now() + reset_in),
                        retry_after: None,
                        status: 403,
                    })
                } else {
                    Ok(PullRequest {
                        draft: true,
                        ..details()
                    })
                }
            });
        let started = tokio::time::Instant::now();

        // Act
        let ended = reviewer(agent, &github, tree.path())
            .review(&pull_request())
            .await;

        // Assert
        assert_eq!(started.elapsed(), waited, "{reset_in:?}");
        assert_eq!(ended.succeeded(), attempts == 2, "{reset_in:?}: {ended:?}");
    }
}

#[tokio::test]
async fn a_model_failure_fails_the_review_with_its_figures() {
    // Arrange
    let (_model, base_url) = ScriptedModel::serve(vec![ScriptedReply::error(400, "bad request")])
        .await
        .expect("the loopback port should bind");
    let agent = agent(&base_url);
    let tree = tree();
    let mut github = host_serving(Diff::Text(DIFF.to_owned()));
    github.expect_post_review().times(0);

    // Act
    let ended = reviewer(agent, &github, tree.path())
        .review(&pull_request())
        .await;

    // Assert
    let (_, failure, figures) = failed(ended);
    assert_eq!(failure, Failure::Model);
    assert!(figures.is_some());
}

#[tokio::test]
async fn a_tree_that_cannot_be_read_fails_the_review_before_the_model_runs() {
    // Arrange
    let agent = agent("http://127.0.0.1:9/v1");
    let tree = tree();
    let missing = tree.path().join("missing");
    let github = host_serving(Diff::Text(DIFF.to_owned()));

    // Act
    let ended = reviewer(agent, &github, &missing)
        .review(&pull_request())
        .await;

    // Assert
    assert!(
        matches!(
            ended,
            Ended::Failed {
                failure: Failure::Storage,
                figures: None,
                ..
            }
        ),
        "{ended:?}"
    );
}

#[tokio::test]
async fn a_post_that_may_have_landed_is_looked_for_before_it_is_sent_again() {
    // Arrange
    let (_model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)])
            .await
            .expect("the loopback port should bind");
    let agent = agent(&base_url);
    let tree = tree();
    let mut github = MockPullRequestHost::new();
    github
        .expect_pull_request()
        .times(1)
        .returning(|_| Ok(details()));
    let mut lookups = 0;
    github
        .expect_marked_review()
        .times(2)
        .returning(move |_, _, _| {
            lookups += 1;
            Ok((lookups == 2).then(|| posted(21)))
        });
    github
        .expect_diff()
        .times(1)
        .returning(|_| Ok(Diff::Text(DIFF.to_owned())));
    github
        .expect_post_review()
        .times(1)
        .returning(|_, _, _, _| Err(refused(502)));

    // Act
    let ended = reviewer(agent, &github, tree.path())
        .review(&pull_request())
        .await;

    // Assert
    assert!(
        matches!(ended, Ended::Submitted { ref review, .. } if *review == posted(21)),
        "{ended:?}"
    );
}

#[tokio::test]
async fn a_post_that_did_not_land_is_sent_again() {
    // Arrange
    let (_model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)])
            .await
            .expect("the loopback port should bind");
    let agent = agent(&base_url);
    let tree = tree();
    let mut github = MockPullRequestHost::new();
    github
        .expect_pull_request()
        .times(1)
        .returning(|_| Ok(details()));
    github
        .expect_marked_review()
        .times(2)
        .returning(|_, _, _| Ok(None));
    github
        .expect_diff()
        .times(1)
        .returning(|_| Ok(Diff::Text(DIFF.to_owned())));
    let mut posts = 0;
    github
        .expect_post_review()
        .times(2)
        .returning(move |_, _, _, _| {
            posts += 1;
            if posts == 1 {
                Err(refused(502))
            } else {
                Ok(posted(22))
            }
        });

    // Act
    let ended = reviewer(agent, &github, tree.path())
        .review(&pull_request())
        .await;

    // Assert
    assert!(
        matches!(ended, Ended::Submitted { ref review, .. } if *review == posted(22)),
        "{ended:?}"
    );
}

#[tokio::test]
async fn a_refused_post_fails_the_review_with_its_figures() {
    // Arrange
    let (_model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)])
            .await
            .expect("the loopback port should bind");
    let agent = agent(&base_url);
    let tree = tree();
    let mut github = host_serving(Diff::Text(DIFF.to_owned()));
    github
        .expect_post_review()
        .times(1)
        .returning(|_, _, _, _| Err(refused(422)));

    // Act
    let ended = reviewer(agent, &github, tree.path())
        .review(&pull_request())
        .await;

    // Assert
    let (_, failure, figures) = failed(ended);
    assert_eq!(failure, Failure::Github);
    assert!(figures.is_some_and(|figures| figures.model_turns == 1));
}

#[tokio::test]
async fn a_lookup_that_fails_after_a_lost_post_fails_the_review() {
    // Arrange
    let (_model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 10_000, 0)])
            .await
            .expect("the loopback port should bind");
    let agent = agent(&base_url);
    let tree = tree();
    let mut github = MockPullRequestHost::new();
    github
        .expect_pull_request()
        .times(1)
        .returning(|_| Ok(details()));
    let mut lookups = 0;
    github
        .expect_marked_review()
        .times(2)
        .returning(move |_, _, _| {
            lookups += 1;
            if lookups == 1 {
                Ok(None)
            } else {
                Err(refused(401))
            }
        });
    github
        .expect_diff()
        .times(1)
        .returning(|_| Ok(Diff::Text(DIFF.to_owned())));
    github
        .expect_post_review()
        .times(1)
        .returning(|_, _, _, _| Err(refused(502)));

    // Act
    let ended = reviewer(agent, &github, tree.path())
        .review(&pull_request())
        .await;

    // Assert
    assert!(
        matches!(
            ended,
            Ended::Failed {
                failure: Failure::Github,
                ..
            }
        ),
        "{ended:?}"
    );
}

#[test]
fn only_a_failure_is_unsuccessful() {
    // Arrange
    let ended = [
        Ended::AlreadyReviewed(posted(1)),
        Ended::Skipped(Skip::Draft),
        Ended::Ignored {
            action: "edited".to_owned(),
        },
        Ended::Failed {
            detail: String::new(),
            failure: Failure::Model,
            figures: None,
        },
    ];

    // Act
    let succeeded = ended.map(|ended| ended.succeeded());

    // Assert
    assert_eq!(succeeded, [true, true, true, false]);
}
