//! Tests of the platform's Sync routes against a fake platform server.

use ag_contracts::{
    TaskContext, TaskContextDependency, TaskContextHumanInput, TaskContextLink, TaskMilestone,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::infra::platform::{
    AccessToken, ClaimId, HttpPlatformClient, PlatformClient, PlatformError, SyncError, SyncHolder,
    SyncHumanInputGate, SyncMcpGrant, SyncMcpToken, SyncProject, SyncProjects, SyncQueue,
    SyncQueueBlockedItem, SyncQueueInProgressItem, SyncQueueMilestone, SyncQueueOwnerItem,
    SyncQueueReadyItem, SyncStart, SyncTask, SyncTaskField, SyncTaskLink, SyncTaskRef, SyncWork,
    SyncWorkInProgress,
};

/// Token the fake platform accepts.
const TOKEN: &str = "agp_test-token";
/// Claim the fake platform issues.
const CLAIM: &str = "clm_secret";

/// Returns the test token.
fn token() -> AccessToken {
    AccessToken::new(TOKEN.to_string())
}

/// Returns the work of a first message.
fn work() -> SyncWork {
    SyncWork {
        brief: "Fix the relay reconnect\n\nIt drops after a suspend.".to_string(),
        not_duplicates: Vec::new(),
        project: "agentty".to_string(),
        repository: "github.com/agentty-xyz/agentty".to_string(),
        session: "Agentty on studio 3f9c2a".to_string(),
        takeover: None,
        task_number: None,
        title: "Fix the relay reconnect".to_string(),
    }
}

/// Returns the reference of task 12 of `agentty`.
fn task_ref() -> SyncTaskRef {
    SyncTaskRef {
        number: 12,
        project: "agentty".to_string(),
    }
}

/// Returns the task object of answers, with its page on `uri`.
fn task_json(uri: &str) -> Value {
    json!({
        "project": "agentty",
        "number": 12,
        "title": "Fix the relay\u{7} reconnect",
        "url": format!("{uri}/sync/projects/agentty/tasks/12"),
    })
}

/// Returns milestone 3 as [`milestone_task_json`] names it, its title fit
/// for the terminal and its goal as sent.
fn milestone() -> TaskMilestone {
    TaskMilestone {
        goal: " Group tasks under goals.\r\nAgents\u{1b} align with them.\n".to_string(),
        number: 3,
        title: "Ship milestones".to_string(),
    }
}

/// Returns the task object of answers in milestone 3, with its page on
/// `uri` and control characters in the milestone's text.
fn milestone_task_json(uri: &str) -> Value {
    let mut task = task_json(uri);
    task["milestone"] = json!({
        "number": 3,
        "title": "Ship\u{7} milestones",
        "goal": " Group tasks under goals.\r\nAgents\u{1b} align with them.\n",
    });

    task
}

/// Starts a fake platform answering `POST route` with `response`, and a
/// client for it.
async fn fake_sync(route: &str, response: ResponseTemplate) -> (MockServer, HttpPlatformClient) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(route))
        .respond_with(response)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client should build");

    (server, client)
}

#[tokio::test]
async fn a_start_sends_only_the_work_and_keeps_the_cleaned_answer() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    let mut in_progress = vec![
        json!({ "number": 9, "title": "Speed up\u{1b} the diff view", "session": "laptop 81ac04", "last_activity_at_ms": 1_767_261_600_000_u64 }),
        json!({ "number": 10, "title": "Unlabelled work", "session": null, "last_activity_at_ms": 5 }),
        json!({ "number": 11, "title": "\u{1b}", "session": "x", "last_activity_at_ms": 5 }),
        json!({ "number": "twelve", "title": "Unreadable", "last_activity_at_ms": 5 }),
    ];
    for number in 20..40 {
        in_progress.push(json!({
            "number": number, "title": "More", "session": "s", "last_activity_at_ms": 1,
        }));
    }
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/work"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .and(body_json(json!({
            "project": "agentty",
            "repository": "github.com/agentty-xyz/agentty",
            "title": "Fix the relay reconnect",
            "brief": "Fix the relay reconnect\n\nIt drops after a suspend.",
            "session": "Agentty on studio 3f9c2a",
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "task": task_json(&uri),
            "claim_id": CLAIM,
            "created": true,
            "in_progress": in_progress,
            "extra": "ignored",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&uri).expect("client");

    // Act
    let start = client
        .start_sync_work(&token(), &work())
        .await
        .expect("start should succeed");

    // Assert
    assert_eq!(start.claim_id, ClaimId::new(CLAIM.to_string()));
    assert!(start.created);
    assert_eq!(
        start.task,
        SyncTask {
            context: None,
            milestone: None,
            number: 12,
            project: "agentty".to_string(),
            title: "Fix the relay reconnect".to_string(),
            url: Some(format!("{uri}/sync/projects/agentty/tasks/12")),
        }
    );
    assert_eq!(start.in_progress.len(), 20);
    assert_eq!(
        start.in_progress[..2],
        [
            SyncWorkInProgress {
                last_activity_at_ms: 1_767_261_600_000,
                number: 9,
                session: Some("laptop 81ac04".to_string()),
                title: "Speed up the diff view".to_string(),
            },
            SyncWorkInProgress {
                last_activity_at_ms: 5,
                number: 10,
                session: None,
                title: "Unlabelled work".to_string(),
            },
        ]
    );
    assert!(!format!("{start:?}").contains(CLAIM));
}

#[tokio::test]
async fn a_repeated_start_names_the_task_it_takes_over_and_the_work_it_is_not() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/work"))
        .and(body_json(json!({
            "project": "agentty",
            "repository": "github.com/agentty-xyz/agentty",
            "title": "Fix the relay reconnect",
            "brief": "Fix the relay reconnect\n\nIt drops after a suspend.",
            "session": "Agentty on studio 3f9c2a",
            "takeover": 12,
            "not_duplicates": [9, 15],
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "task": task_json(&uri),
            "claim_id": CLAIM,
            "in_progress": "not a list",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&uri).expect("client");
    let work = SyncWork {
        not_duplicates: vec![9, 15],
        takeover: Some(12),
        ..work()
    };

    // Act
    let start = client.start_sync_work(&token(), &work).await;

    // Assert
    let start = start.expect("start should succeed");
    assert!(!start.created);
    assert_eq!(start.in_progress, Vec::new());
}

#[tokio::test]
async fn a_task_page_is_kept_only_when_it_is_one_of_the_platform_pages() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    let pages = [
        json!("https://evil.example/sync/projects/agentty/tasks/12"),
        json!(format!("{uri}.evil.example/tasks/12")),
        json!(format!("{uri}/tasks/12\u{1b}")),
        json!(format!("{uri}/{}", "a".repeat(2100))),
        json!(null),
    ];

    for page in pages {
        server.reset().await;
        let mut task = task_json(&uri);
        task["url"] = page;
        Mock::given(method("POST"))
            .and(path("/api/v1/sync/work"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "task": task, "claim_id": CLAIM })),
            )
            .mount(&server)
            .await;
        let client = HttpPlatformClient::new(&uri).expect("client");

        // Act
        let start = client.start_sync_work(&token(), &work()).await;

        // Assert
        assert_eq!(start.expect("start should succeed").task.url, None);
    }
}

#[tokio::test]
async fn a_tasks_milestone_is_kept_only_within_the_contract_and_never_fails_the_start() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    let within = |title: &str, goal: Option<&str>| {
        Some(TaskMilestone {
            goal: goal.unwrap_or_default().to_string(),
            number: 3,
            title: title.to_string(),
        })
    };
    let longest_title = "\u{e9}".repeat(200);
    let longest_goal = "g".repeat(4000);
    let cases = [
        (None, None),
        (Some(json!(null)), None),
        (
            milestone_task_json(&uri).get("milestone").cloned(),
            Some(milestone()),
        ),
        (
            Some(json!({ "number": 3, "title": "Ship" })),
            within("Ship", None),
        ),
        (
            Some(json!({ "number": 3, "title": longest_title, "goal": longest_goal })),
            within(&longest_title, Some(&longest_goal)),
        ),
        (Some(json!({ "number": 3, "title": "", "goal": "" })), None),
        (
            Some(json!({ "number": 3, "title": "t".repeat(201), "goal": "" })),
            None,
        ),
        (
            Some(json!({ "number": 3, "title": "Ship", "goal": "g".repeat(4001) })),
            None,
        ),
        (
            Some(json!({ "number": 0, "title": "Ship", "goal": "" })),
            None,
        ),
        (
            Some(json!({ "number": "three", "title": "Ship", "goal": "" })),
            None,
        ),
        (
            Some(json!({ "number": 3, "title": " \u{1b} ", "goal": "" })),
            None,
        ),
        (Some(json!("M3 Ship milestones")), None),
    ];

    for (field, expected) in cases {
        server.reset().await;
        let mut task = task_json(&uri);
        if let Some(field) = field {
            task["milestone"] = field;
        }
        Mock::given(method("POST"))
            .and(path("/api/v1/sync/work"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "task": task, "claim_id": CLAIM })),
            )
            .mount(&server)
            .await;
        let client = HttpPlatformClient::new(&uri).expect("client");

        // Act
        let start = client.start_sync_work(&token(), &work()).await;

        // Assert
        assert_eq!(
            start.expect("start should succeed").task.milestone,
            expected
        );
    }
}

#[test]
fn a_dropped_milestone_is_logged_and_leaves_the_task_without_one() {
    // Arrange
    let uri = "https://platform.example";
    let mut task = task_json(uri);
    task["milestone"] = json!({ "number": 0, "title": "Ship milestones", "goal": "" });
    let task: SyncTaskField = serde_json::from_value(task).expect("task should parse");
    crate::test_support::enable_tracing_log_fallback();

    // Act
    let task = task.validate(uri);

    // Assert
    let task = task.expect("the task should be kept");
    assert_eq!(task.milestone, None);
    assert_eq!(task.number, 12);
}

#[tokio::test]
async fn a_start_refuses_answers_it_cannot_trust() {
    // Arrange
    let uri = "http://127.0.0.1:1";
    let mut bad_project = task_json(uri);
    bad_project["project"] = json!("../admin");
    let mut no_number = task_json(uri);
    no_number["number"] = json!(0);
    let mut blank_title = task_json(uri);
    blank_title["title"] = json!(" \u{1b} ");
    let answers = [
        json!({ "task": bad_project, "claim_id": CLAIM }),
        json!({ "task": no_number, "claim_id": CLAIM }),
        json!({ "task": blank_title, "claim_id": CLAIM }),
        json!({ "task": task_json(uri), "claim_id": "" }),
        json!({ "task": task_json(uri), "claim_id": "clm_\n" }),
        json!({ "task": task_json(uri), "claim_id": "c".repeat(257) }),
        json!({ "claim_id": CLAIM }),
    ];

    for answer in answers {
        let (_server, client) = fake_sync(
            "/api/v1/sync/work",
            ResponseTemplate::new(200).set_body_json(answer),
        )
        .await;

        // Act
        let start = client.start_sync_work(&token(), &work()).await;

        // Assert
        assert_eq!(
            start,
            Err(SyncError::Failed(PlatformError::InvalidResponse))
        );
    }
}

#[tokio::test]
async fn a_start_outside_the_contract_is_never_sent() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");
    let works = [
        SyncWork {
            project: "../admin".to_string(),
            ..work()
        },
        SyncWork {
            project: String::new(),
            ..work()
        },
        SyncWork {
            repository: "github.com/caf\u{e9}/agentty".to_string(),
            ..work()
        },
        SyncWork {
            repository: "github.com".to_string(),
            ..work()
        },
        SyncWork {
            title: String::new(),
            ..work()
        },
        SyncWork {
            title: "t".repeat(201),
            ..work()
        },
        SyncWork {
            brief: "b".repeat(4001),
            ..work()
        },
        SyncWork {
            session: "s".repeat(101),
            ..work()
        },
        SyncWork {
            session: String::new(),
            ..work()
        },
    ];

    for work in works {
        // Act
        let start = client.start_sync_work(&token(), &work).await;

        // Assert
        assert_eq!(start, Err(SyncError::Failed(PlatformError::InvalidRequest)));
    }
    server.verify().await;
}

#[tokio::test]
async fn a_conflict_names_the_task_and_its_holder() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    let holders = [
        (
            json!({ "session": "laptop\u{7} 81ac04", "claimed_at_ms": 1, "last_activity_at_ms": 2 }),
            Some("laptop 81ac04".to_string()),
        ),
        (
            json!({ "session": null, "claimed_at_ms": 1, "last_activity_at_ms": 2 }),
            None,
        ),
    ];

    for (holder, expected_session) in holders {
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/sync/work"))
            .respond_with(ResponseTemplate::new(409).set_body_json(json!({
                "error": "task_in_progress",
                "message": "Another session is working on task #12",
                "task": milestone_task_json(&uri),
                "holder": holder,
            })))
            .mount(&server)
            .await;
        let client = HttpPlatformClient::new(&uri).expect("client");

        // Act
        let start = client.start_sync_work(&token(), &work()).await;

        // Assert
        assert_eq!(
            start,
            Err(SyncError::TaskInProgress {
                holder: SyncHolder {
                    last_activity_at_ms: 2,
                    session: expected_session,
                },
                task: Box::new(SyncTask {
                    context: None,
                    milestone: Some(milestone()),
                    number: 12,
                    project: "agentty".to_string(),
                    title: "Fix the relay reconnect".to_string(),
                    url: Some(format!("{uri}/sync/projects/agentty/tasks/12")),
                }),
            })
        );
    }
}

#[tokio::test]
async fn sync_failures_map_to_what_the_session_does_next() {
    // Arrange: the status, the body, then the error.
    let incomplete_conflict = json!({ "error": "task_in_progress", "task": task_json("x") });
    let mut bad_task = task_json("x");
    bad_task["project"] = json!("a/b");
    let untrusted_conflict = json!({
        "error": "task_in_progress",
        "task": bad_task,
        "holder": { "session": "s", "claimed_at_ms": 1, "last_activity_at_ms": 2 },
    });
    let cases = [
        (409, json!({ "error": "claim_lost" }), SyncError::ClaimLost),
        (
            409,
            json!({ "error": "task_closed" }),
            SyncError::TaskClosed,
        ),
        (
            403,
            json!({ "error": "sync_disabled" }),
            SyncError::SyncDisabled,
        ),
        (
            403,
            json!({ "error": "waitlisted" }),
            SyncError::Failed(PlatformError::Waitlisted),
        ),
        (
            401,
            json!({ "error": "invalid_token" }),
            SyncError::Failed(PlatformError::InvalidToken),
        ),
        (
            400,
            json!({ "error": "invalid_request", "message": "Bad body." }),
            SyncError::Failed(PlatformError::Rejected {
                message: Some("Bad body.".to_string()),
                status: 400,
            }),
        ),
        (
            503,
            json!({ "error": "sync_unavailable" }),
            SyncError::Failed(PlatformError::Rejected {
                message: None,
                status: 503,
            }),
        ),
        (
            409,
            incomplete_conflict,
            SyncError::Failed(PlatformError::InvalidResponse),
        ),
        (
            409,
            untrusted_conflict,
            SyncError::Failed(PlatformError::InvalidResponse),
        ),
    ];

    for (status, body, expected) in cases {
        let (_server, client) = fake_sync(
            "/api/v1/sync/work",
            ResponseTemplate::new(status).set_body_json(body),
        )
        .await;

        // Act
        let start = client.start_sync_work(&token(), &work()).await;

        // Assert
        assert_eq!(start, Err(expected));
    }
}

#[tokio::test]
async fn a_milestone_required_answer_keeps_only_a_plain_bounded_message() {
    // Arrange: the status, the body, then the error.
    let cases = [
        (
            409,
            json!({
                "error": "milestone_required",
                "message": "No open milestone of project agentty fits this work.\n\tCreate one,\u{7} then start again.  ",
            }),
            SyncError::MilestoneRequired {
                message: Some(
                    "No open milestone of project agentty fits this work. Create one, then start \
                     again."
                        .to_string(),
                ),
            },
        ),
        (
            409,
            json!({
                "error": "milestone_required",
                "message": "Create\u{202E} a\u{2066} mile\u{200B}stone\u{E0041}\u{3164}\u{FE0F}\u{E0100}.",
            }),
            SyncError::MilestoneRequired {
                message: Some("Create a milestone.".to_string()),
            },
        ),
        (
            409,
            json!({ "error": "milestone_required", "message": "Create\na\tmilestone\u{7}." }),
            SyncError::MilestoneRequired {
                message: Some("Create a milestone.".to_string()),
            },
        ),
        (
            409,
            json!({
                "error": "milestone_required",
                "message": "Create\u{85}a\u{2028}mile\u{2029}stone\u{A0}now.",
            }),
            SyncError::MilestoneRequired {
                message: Some("Create a mile stone now.".to_string()),
            },
        ),
        (
            409,
            json!({ "error": "milestone_required", "message": "\u{202E}\u{200B}\u{E0041}" }),
            SyncError::MilestoneRequired { message: None },
        ),
        (
            409,
            json!({ "error": "milestone_required", "message": "é".repeat(400) }),
            SyncError::MilestoneRequired {
                message: Some("é".repeat(300)),
            },
        ),
        (
            409,
            json!({ "error": "milestone_required", "message": "x".repeat(400) }),
            SyncError::MilestoneRequired {
                message: Some("x".repeat(300)),
            },
        ),
        (
            409,
            json!({ "error": "milestone_required", "message": " \u{7}\n " }),
            SyncError::MilestoneRequired { message: None },
        ),
        (
            409,
            json!({ "error": "milestone_required" }),
            SyncError::MilestoneRequired { message: None },
        ),
    ];

    for (status, body, expected) in cases {
        let (_server, client) = fake_sync(
            "/api/v1/sync/work",
            ResponseTemplate::new(status).set_body_json(body),
        )
        .await;

        // Act
        let start = client.start_sync_work(&token(), &work()).await;

        // Assert
        assert_eq!(start, Err(expected));
    }
}

#[tokio::test]
async fn activity_finish_and_release_send_the_claim_to_the_task_route() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    let routes = [
        (
            "activity",
            json!({ "claim_id": CLAIM }),
            ResponseTemplate::new(204),
        ),
        (
            "finish",
            json!({
                "claim_id": CLAIM,
                "summary": "Fix the relay reconnect",
                "result_url": "https://github.com/agentty-xyz/agentty/pull/7",
            }),
            ResponseTemplate::new(200).set_body_json(json!({ "task": task_json(&uri) })),
        ),
        (
            "release",
            json!({ "claim_id": CLAIM }),
            ResponseTemplate::new(200),
        ),
    ];
    for (route, body, response) in routes {
        Mock::given(method("POST"))
            .and(path(format!(
                "/api/v1/sync/projects/agentty/tasks/12/{route}"
            )))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .and(body_json(body))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
    }
    let client = HttpPlatformClient::new(&uri).expect("client");
    let claim = ClaimId::new(CLAIM.to_string());

    // Act
    let activity = client
        .report_sync_activity(&token(), &task_ref(), &claim)
        .await;
    let finish = client
        .finish_sync_task(
            &token(),
            &task_ref(),
            &claim,
            "Fix the relay reconnect",
            Some("https://github.com/agentty-xyz/agentty/pull/7".to_string()),
            None,
        )
        .await;
    let release = client
        .release_sync_task(&token(), &task_ref(), &claim)
        .await;

    // Assert
    assert_eq!(activity, Ok(()));
    assert_eq!(finish, Ok(()));
    assert_eq!(release, Ok(()));
    server.verify().await;
}

#[tokio::test]
async fn a_finish_without_a_review_request_sends_only_the_summary() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/tasks/12/finish"))
        .and(body_json(json!({ "claim_id": CLAIM, "summary": "Done." })))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({ "error": "task_closed" })))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");

    // Act
    let finish = client
        .finish_sync_task(
            &token(),
            &task_ref(),
            &ClaimId::new(CLAIM.to_string()),
            "Done.",
            None,
            None,
        )
        .await;

    // Assert
    assert_eq!(finish, Err(SyncError::TaskClosed));
}

#[tokio::test]
async fn finish_with_criteria_met_serializes_array_and_maps_invalid_request_answer() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/tasks/12/finish"))
        .and(body_json(json!({
            "claim_id": CLAIM,
            "summary": "Done.",
            "criteria_met": [1, 2]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "task": {} })))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");
    let claim = ClaimId::new(CLAIM.to_string());

    // Act & Assert: confirmed criteria serialize when provided.
    client
        .finish_sync_task(
            &token(),
            &task_ref(),
            &claim,
            "Done.",
            None,
            Some(vec![1, 2]),
        )
        .await
        .expect("finish with criteria_met should succeed");
    server.verify().await;

    // Act & Assert: `422 invalid_request` maps to `PlatformError::Rejected`.
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/tasks/12/finish"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "error": "invalid_request",
            "message": "Criteria do not match"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let rejected = client
        .finish_sync_task(&token(), &task_ref(), &claim, "Done.", None, Some(vec![1]))
        .await;
    assert_eq!(
        rejected,
        Err(SyncError::Failed(PlatformError::Rejected {
            message: Some("Criteria do not match".to_string()),
            status: 422,
        }))
    );
}

#[tokio::test]
async fn task_requests_outside_the_contract_are_never_sent() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");
    let claim = ClaimId::new(CLAIM.to_string());
    let unsafe_projects = ["", ".", "..", "a/b", "a?b", &"p".repeat(101)];

    // Act, Assert
    for project in unsafe_projects {
        let task = SyncTaskRef {
            number: 12,
            project: project.to_string(),
        };
        let activity = client.report_sync_activity(&token(), &task, &claim).await;
        let release = client.release_sync_task(&token(), &task, &claim).await;
        let finish = client
            .finish_sync_task(&token(), &task, &claim, "Done.", None, None)
            .await;
        for result in [activity, release, finish] {
            assert_eq!(
                result,
                Err(SyncError::Failed(PlatformError::InvalidRequest))
            );
        }
    }
    for summary in [String::new(), "s".repeat(2001)] {
        let finish = client
            .finish_sync_task(&token(), &task_ref(), &claim, &summary, None, None)
            .await;
        assert_eq!(
            finish,
            Err(SyncError::Failed(PlatformError::InvalidRequest))
        );
    }
    for criteria in [Vec::new(), vec![0], (1..=11).collect::<Vec<_>>()] {
        let finish = client
            .finish_sync_task(&token(), &task_ref(), &claim, "Done.", None, Some(criteria))
            .await;
        assert_eq!(
            finish,
            Err(SyncError::Failed(PlatformError::InvalidRequest))
        );
    }
    server.verify().await;
}

#[tokio::test]
async fn an_unreachable_platform_fails_a_sync_request_plainly() {
    // Arrange: nothing listens on the platform address.
    let unused = std::net::TcpListener::bind("127.0.0.1:0").expect("port");
    let address = unused.local_addr().expect("address");
    drop(unused);
    let client = HttpPlatformClient::new(&format!("http://{address}")).expect("client");

    // Act
    let start = client.start_sync_work(&token(), &work()).await;

    // Assert
    assert_eq!(start, Err(SyncError::Failed(PlatformError::Unreachable)));
}

#[test]
fn sync_errors_and_claims_read_plainly_without_the_claim() {
    // Arrange
    let claim = ClaimId::new(CLAIM.to_string());
    let conflict = SyncError::TaskInProgress {
        holder: SyncHolder {
            last_activity_at_ms: 0,
            session: None,
        },
        task: Box::new(SyncTask {
            context: None,
            milestone: None,
            number: 12,
            project: "agentty".to_string(),
            title: "Fix".to_string(),
            url: None,
        }),
    };

    // Act
    let texts = [
        conflict.to_string(),
        SyncError::ClaimLost.to_string(),
        SyncError::TaskClosed.to_string(),
        SyncError::SyncDisabled.to_string(),
        SyncError::MilestoneRequired {
            message: Some("Create a milestone.".to_string()),
        }
        .to_string(),
        SyncError::MilestoneRequired { message: None }.to_string(),
        SyncError::ProjectUnavailable {
            message: Some("Choose another project.".to_string()),
        }
        .to_string(),
        SyncError::ProjectUnavailable { message: None }.to_string(),
        SyncError::Failed(PlatformError::Unreachable).to_string(),
        PlatformError::InvalidRequest.to_string(),
    ];

    // Assert
    assert_eq!(format!("{claim:?}"), "ClaimId(<redacted>)");
    assert_eq!(claim.expose(), CLAIM);
    assert_eq!(
        texts,
        [
            "Another session holds task #12.",
            "This session no longer holds the task.",
            "The task was finished or canceled elsewhere.",
            "The platform does not offer Sync to this account.",
            "Create a milestone.",
            "No open milestone of the platform's Sync fits this work. Create one for the new \
             initiative, then start again.",
            "Choose another project.",
            "The account has no Sync project with the chosen key.",
            "Could not reach the platform.",
            "The request does not fit what the platform accepts, so it was not sent.",
        ]
    );
}

#[test]
fn a_held_task_names_its_project_and_number_for_later_requests() {
    // Arrange
    let start = SyncStart {
        claim_id: ClaimId::new(CLAIM.to_string()),
        created: true,
        in_progress: Vec::new(),
        task: SyncTask {
            context: None,
            milestone: None,
            number: 12,
            project: "agentty".to_string(),
            title: "Fix".to_string(),
            url: None,
        },
    };

    // Act
    let reference = start.task.reference();

    // Assert
    assert_eq!(reference, task_ref());
}

#[tokio::test]
async fn an_unavailable_project_answer_keeps_only_a_plain_bounded_message() {
    // Arrange: the status, the body, then the error.
    let cases = [
        (
            404,
            json!({ "error": "project_unavailable", "message": "No such\u{7} project." }),
            SyncError::ProjectUnavailable {
                message: Some("No such project.".to_string()),
            },
        ),
        (
            404,
            json!({ "error": "project_unavailable" }),
            SyncError::ProjectUnavailable { message: None },
        ),
        (
            422,
            json!({ "error": "project_required", "message": "Name a project." }),
            SyncError::Failed(PlatformError::Rejected {
                message: Some("Name a project.".to_string()),
                status: 422,
            }),
        ),
    ];

    for (status, body, expected) in cases {
        let (_server, client) = fake_sync(
            "/api/v1/sync/work",
            ResponseTemplate::new(status).set_body_json(body),
        )
        .await;

        // Act
        let start = client.start_sync_work(&token(), &work()).await;

        // Assert
        assert_eq!(start, Err(expected));
    }
}

#[tokio::test]
async fn the_project_list_keeps_the_projects_the_terminal_can_show() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sync/projects"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "projects": [
                {
                    "key": "agentty",
                    "name": "Agent\u{1b}ty",
                    "repository": "github.com/agentty-xyz/agentty",
                    "milestones": [{ "number": 1, "title": "Ship" }],
                },
                { "key": "notes", "name": "Notes", "repository": null },
                { "key": "bare", "name": " \u{1b} " },
                { "key": "../admin", "name": "Unsafe", "repository": null },
                { "name": "No key" },
                "not a project",
            ],
            "more_projects": 3,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");

    // Act
    let projects = client.list_sync_projects(&token()).await;

    // Assert
    assert_eq!(
        projects,
        Ok(SyncProjects {
            more_projects: 6,
            projects: vec![
                SyncProject {
                    key: "agentty".to_string(),
                    name: "Agentty".to_string(),
                    repository: Some("github.com/agentty-xyz/agentty".to_string()),
                },
                SyncProject {
                    key: "notes".to_string(),
                    name: "Notes".to_string(),
                    repository: None,
                },
                SyncProject {
                    key: "bare".to_string(),
                    name: "bare".to_string(),
                    repository: None,
                },
            ],
        })
    );
}

#[tokio::test]
async fn a_project_list_that_is_not_whole_is_invalid_and_a_failure_is_a_sync_error() {
    // A list that does not say how many projects it left out is not read.
    let invalid = || SyncError::Failed(PlatformError::InvalidResponse);
    // Arrange: the status, the body, then the answer.
    let cases = [
        (
            200,
            json!({ "projects": [], "more_projects": 0 }),
            Ok(SyncProjects::default()),
        ),
        (200, json!({ "more_projects": 0 }), Err(invalid())),
        (200, json!({ "projects": [] }), Err(invalid())),
        (
            200,
            json!({ "projects": "none", "more_projects": 0 }),
            Err(invalid()),
        ),
        (
            403,
            json!({ "error": "sync_disabled" }),
            Err(SyncError::SyncDisabled),
        ),
    ];

    for (status, body, expected) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/sync/projects"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        let client = HttpPlatformClient::new(&server.uri()).expect("client");

        // Act
        let projects = client.list_sync_projects(&token()).await;

        // Assert
        assert_eq!(projects, expected);
    }
}

#[tokio::test]
async fn an_unreadable_project_list_is_an_invalid_response() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sync/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");

    // Act
    let projects = client.list_sync_projects(&token()).await;

    // Assert
    assert_eq!(
        projects,
        Err(SyncError::Failed(PlatformError::InvalidResponse))
    );
}

#[tokio::test]
async fn starting_explicit_task_number_omits_title_and_brief_and_parses_task_context() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/work"))
        .and(body_json(json!({
            "project": "agentty",
            "repository": "github.com/agentty-xyz/agentty",
            "session": "Agentty on studio 3f9c2a",
            "task_number": 14,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "claim_id": CLAIM,
            "created": false,
            "in_progress": [],
            "task": {
                "project": "agentty",
                "number": 14,
                "title": "Add queue picker",
                "url": format!("{uri}/sync/projects/agentty/tasks/14"),
                "brief": "Build queue picker\r\nSupport\tmulti-select\u{200B}\u{034F}\u{3164}\u{E0100}.\u{85}Last\u{2028}Done",
                "acceptance_criteria": ["Lists ready tasks", "Spawns sessions", " "],
                "depends_on": [
                    { "number": 0, "title": "Invalid dep", "state": "done" },
                    { "number": 13, "title": "Add queue route", "state": "done" }
                ],
                "links": [
                    { "label": "PR", "target": "https://github.com/agentty-xyz/agentty/pull/42" },
                    { "target": "   " }
                ],
                "human_input": {
                    "recorded_at_ms": 1_767_261_600_000_u64,
                    "recorded_by": "octocat",
                    "text": "Use `t` shortcut."
                }
            },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&uri).expect("client");
    let explicit = SyncWork {
        brief: String::new(),
        task_number: Some(14),
        title: String::new(),
        ..work()
    };

    // Act
    let started = client
        .start_sync_work(&token(), &explicit)
        .await
        .expect("explicit start");

    // Assert
    assert!(!started.created);
    assert_eq!(started.task.number, 14);
    assert_eq!(
        started.task.context,
        Some(TaskContext {
            acceptance_criteria: vec![
                "Lists ready tasks".to_string(),
                "Spawns sessions".to_string()
            ],
            brief: "Build queue picker\nSupport multi-select.\nLast\nDone".to_string(),
            depends_on: vec![TaskContextDependency {
                number: 13,
                state: "done".to_string(),
                title: "Add queue route".to_string(),
            }],
            human_input: Some(TaskContextHumanInput {
                recorded_at_ms: 1_767_261_600_000,
                recorded_by: "octocat".to_string(),
                text: "Use `t` shortcut.".to_string(),
            }),
            links: vec![TaskContextLink {
                label: Some("PR".to_string()),
                target: "https://github.com/agentty-xyz/agentty/pull/42".to_string(),
            }],
        })
    );
}

#[tokio::test]
async fn explicit_work_rejects_invalid_combinations_and_maps_human_input_required() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/work"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error": "human_input_required",
            "message": "Pick the keybinding",
            "task": milestone_task_json(&uri),
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&uri).expect("client");

    // Act & Assert invalid local combinations never hit the wire
    for bad in [
        SyncWork {
            task_number: Some(0),
            title: String::new(),
            brief: String::new(),
            ..work()
        },
        SyncWork {
            task_number: Some(14),
            takeover: Some(14),
            title: String::new(),
            brief: String::new(),
            ..work()
        },
        SyncWork {
            task_number: Some(14),
            not_duplicates: vec![1],
            title: String::new(),
            brief: String::new(),
            ..work()
        },
    ] {
        assert_eq!(
            client.start_sync_work(&token(), &bad).await,
            Err(SyncError::Failed(PlatformError::InvalidRequest))
        );
    }

    let missing_task_res = client
        .start_sync_work(
            &token(),
            &SyncWork {
                task_number: Some(12),
                title: String::new(),
                brief: String::new(),
                ..work()
            },
        )
        .await;
    assert!(matches!(
        missing_task_res,
        Err(SyncError::HumanInputRequired {
            message: Some(ref msg),
            ref task,
        }) if msg == "Pick the keybinding" && task.number == 12
    ));

    // Display formatting with and without message
    assert_eq!(
        SyncError::HumanInputRequired {
            message: None,
            task: Box::new(SyncTask {
                context: None,
                milestone: None,
                number: 12,
                project: "agentty".to_string(),
                title: "Fix".to_string(),
                url: None,
            }),
        }
        .to_string(),
        "Task #12 requires a person's input before it can start."
    );

    // Malformed human_input_required conflict answers map to InvalidResponse
    for body in [
        json!({ "error": "human_input_required" }),
        json!({ "error": "human_input_required", "task": { "project": "../bad", "number": 1, "title": "x" } }),
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/sync/work"))
            .respond_with(ResponseTemplate::new(409).set_body_json(body))
            .mount(&server)
            .await;
        assert_eq!(
            client.start_sync_work(&token(), &work()).await,
            Err(SyncError::Failed(PlatformError::InvalidResponse))
        );
    }
}

fn sample_queue_json(uri: &str) -> serde_json::Value {
    json!({
        "project": "agentty",
        "ready": [
            {
                "number": 14,
                "title": "Add queue picker",
                "url": format!("{uri}/sync/projects/agentty/tasks/14"),
                "kind": "task",
                "repository": "agentty-xyz/agentty",
                "milestone": { "number": 25, "title": "Integrate Sync" },
                "human_input_required": { "what": "Pick keybinding", "when": "before_start" }
            },
            {
                "number": 0,
                "title": "Invalid ready",
                "kind": "task",
                "milestone": { "number": 1, "title": "M" }
            },
            {
                "number": 99,
                "title": "Zero milestone",
                "kind": "task",
                "milestone": { "number": 0, "title": "M" }
            }
        ],
        "in_progress": [
            {
                "number": 12,
                "title": "Fix relay",
                "url": "https://other.example/bad",
                "repository": "agentty-xyz/agentty",
                "milestone": { "number": 3, "title": "Relay" },
                "stale": true,
                "holder": { "session": "laptop 1", "claimed_at_ms": 1, "last_activity_at_ms": 2 }
            },
            { "number": 0, "title": "Bad", "milestone": { "number": 0, "title": "M" }, "holder": { "last_activity_at_ms": 1 } }
        ],
        "blocked": [
            {
                "number": 16,
                "title": "Deploy",
                "repository": "agentty-xyz/agentty",
                "milestone": { "number": 25, "title": "Integrate Sync" },
                "reason": "Waiting on #15",
                "broken": [15]
            },
            { "number": 0, "title": "Bad", "milestone": { "number": 1, "title": "M" } }
        ],
        "owner_queue": [
            {
                "number": 18,
                "title": "Approve release",
                "repository": "agentty-xyz/agentty",
                "milestone": { "number": 25, "title": "Integrate Sync" },
                "holds_up": 2,
                "level": "required",
                "when": "before_start",
                "what": "Approve schema"
            },
            { "number": 0, "title": "Bad", "milestone": { "number": 1, "title": "M" }, "level": "required" }
        ],
        "more_ready": 1,
        "more_in_progress": 0,
        "more_blocked": 0,
        "more_owner_queue": 0
    })
}

#[tokio::test]
async fn sync_queue_parses_all_groups_counts_dropped_entries_and_validates_inputs() {
    // Arrange
    let server = MockServer::start().await;
    let uri = server.uri();
    Mock::given(method("GET"))
        .and(path("/api/v1/sync/projects/agentty/queue"))
        .and(query_param("repository", "github.com/agentty-xyz/agentty"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(sample_queue_json(&uri)))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&uri).expect("client");

    // Act
    let refused_project = client.sync_queue(&token(), "../bad", None).await;
    let refused_repo = client
        .sync_queue(&token(), "agentty", Some("bad".to_string()))
        .await;
    let queue = client
        .sync_queue(
            &token(),
            "agentty",
            Some("github.com/agentty-xyz/agentty".to_string()),
        )
        .await
        .expect("queue");

    // Assert
    assert_eq!(
        refused_project,
        Err(SyncError::Failed(PlatformError::InvalidRequest))
    );
    assert_eq!(
        refused_repo,
        Err(SyncError::Failed(PlatformError::InvalidRequest))
    );
    assert_eq!(
        queue,
        SyncQueue {
            project: "agentty".to_string(),
            ready: vec![SyncQueueReadyItem {
                human_input_required: Some(SyncHumanInputGate {
                    what: "Pick keybinding".to_string(),
                    when: "before_start".to_string(),
                }),
                kind: "task".to_string(),
                milestone: SyncQueueMilestone {
                    number: 25,
                    title: "Integrate Sync".to_string(),
                },
                number: 14,
                repository: Some("agentty-xyz/agentty".to_string()),
                title: "Add queue picker".to_string(),
                url: Some(format!("{uri}/sync/projects/agentty/tasks/14")),
            }],
            in_progress: vec![SyncQueueInProgressItem {
                holder: SyncHolder {
                    last_activity_at_ms: 2,
                    session: Some("laptop 1".to_string()),
                },
                milestone: SyncQueueMilestone {
                    number: 3,
                    title: "Relay".to_string(),
                },
                number: 12,
                repository: Some("agentty-xyz/agentty".to_string()),
                stale: true,
                title: "Fix relay".to_string(),
                url: None,
            }],
            blocked: vec![SyncQueueBlockedItem {
                broken: vec![15],
                milestone: SyncQueueMilestone {
                    number: 25,
                    title: "Integrate Sync".to_string(),
                },
                number: 16,
                reason: Some("Waiting on #15".to_string()),
                repository: Some("agentty-xyz/agentty".to_string()),
                title: "Deploy".to_string(),
                url: None,
            }],
            owner_queue: vec![SyncQueueOwnerItem {
                holds_up: Some(2),
                level: "required".to_string(),
                milestone: SyncQueueMilestone {
                    number: 25,
                    title: "Integrate Sync".to_string(),
                },
                number: 18,
                repository: Some("agentty-xyz/agentty".to_string()),
                title: "Approve release".to_string(),
                url: None,
                what: Some("Approve schema".to_string()),
                when: Some("before_start".to_string()),
            }],
            more_ready: 3,
            more_in_progress: 1,
            more_blocked: 1,
            more_owner_queue: 1,
        }
    );
}

#[tokio::test]
async fn sync_queue_rejects_invalid_responses_and_encodes_colons() {
    // Arrange
    let server = MockServer::start().await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");

    // Act & Assert
    for body in [
        json!({ "project": "../bad", "more_ready": 0, "more_in_progress": 0, "more_blocked": 0, "more_owner_queue": 0 }),
        json!("bad"),
    ] {
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/sync/projects/agentty/queue"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        assert_eq!(
            client.sync_queue(&token(), "agentty", None).await,
            Err(SyncError::Failed(PlatformError::InvalidResponse))
        );
    }

    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sync/projects/agentty/queue"))
        .and(query_param("repository", "github.com:agentty-xyz/agentty"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "project": "agentty",
            "ready": [],
            "in_progress": [],
            "blocked": [],
            "owner_queue": [],
            "more_ready": 0,
            "more_in_progress": 0,
            "more_blocked": 0,
            "more_owner_queue": 0
        })))
        .expect(1)
        .mount(&server)
        .await;
    let empty_queue = client
        .sync_queue(
            &token(),
            "agentty",
            Some("github.com:agentty-xyz/agentty".to_string()),
        )
        .await
        .expect("colon repo queue");
    assert_eq!(empty_queue.project, "agentty");
}

#[tokio::test]
async fn mint_sync_mcp_token_accepts_https_and_loopback_urls_and_redacts_secret() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/mcp-token"))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "mcp_url": "https://sync.agentty.xyz/mcp/agentty/",
            "token": "ags_ephemeral-secret",
            "expires_at_ms": 1_800_000_000_000_u64,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");

    // Act
    let grant = client
        .mint_sync_mcp_token(&token(), "agentty")
        .await
        .expect("https grant");

    // Assert
    assert_eq!(
        grant,
        SyncMcpGrant {
            expires_at_ms: 1_800_000_000_000_u64,
            mcp_url: "https://sync.agentty.xyz/mcp/agentty".to_string(),
            token: SyncMcpToken::new("ags_ephemeral-secret".to_string()),
        }
    );
    assert_eq!(grant.token.expose(), "ags_ephemeral-secret");
    assert_eq!(format!("{:?}", grant.token), "SyncMcpToken(<redacted>)");

    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/mcp-token"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "mcp_url": "http://127.0.0.1:4100/mcp/agentty",
            "token": "ags_local-secret",
            "expires_at_ms": 42_u64,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let loopback_grant = client
        .mint_sync_mcp_token(&token(), "agentty")
        .await
        .expect("loopback grant");
    assert_eq!(loopback_grant.mcp_url, "http://127.0.0.1:4100/mcp/agentty");
}

#[tokio::test]
async fn mint_sync_mcp_token_rejects_bad_project_invalid_responses_and_errors() {
    // Arrange
    let server = MockServer::start().await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");

    // Act & Assert — bad project never dials the server.
    assert_eq!(
        client.mint_sync_mcp_token(&token(), "../bad").await,
        Err(SyncError::Failed(PlatformError::InvalidRequest))
    );

    for invalid_body in [
        json!("not-an-object"),
        json!({
            "mcp_url": "http://sync.example.com/mcp/agentty",
            "token": "ags_secret",
            "expires_at_ms": 100,
        }),
        json!({
            "mcp_url": "ftp://sync.example.com/mcp/agentty",
            "token": "ags_secret",
            "expires_at_ms": 100,
        }),
        json!({
            "mcp_url": "https://sync.example.com/mcp/agentty",
            "token": "agp_wrong-prefix",
            "expires_at_ms": 100,
        }),
        json!({
            "mcp_url": "https://sync.example.com/mcp/agentty",
            "token": "ags_",
            "expires_at_ms": 100,
        }),
        json!({
            "mcp_url": "https://sync.example.com/mcp/agentty",
            "token": "ags_secret",
            "expires_at_ms": 0,
        }),
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/sync/projects/agentty/mcp-token"))
            .respond_with(ResponseTemplate::new(201).set_body_json(invalid_body))
            .mount(&server)
            .await;
        assert_eq!(
            client.mint_sync_mcp_token(&token(), "agentty").await,
            Err(SyncError::Failed(PlatformError::InvalidResponse))
        );
    }

    for (status, body, expected) in [
        (
            401,
            json!({ "error": "invalid_token" }),
            SyncError::Failed(PlatformError::InvalidToken),
        ),
        (
            403,
            json!({ "error": "waitlisted" }),
            SyncError::Failed(PlatformError::Waitlisted),
        ),
        (
            403,
            json!({ "error": "sync_disabled" }),
            SyncError::SyncDisabled,
        ),
        (
            404,
            json!({ "error": "project_unavailable", "message": "Missing project" }),
            SyncError::ProjectUnavailable {
                message: Some("Missing project".to_string()),
            },
        ),
        (
            503,
            json!({ "error": "sync_unavailable" }),
            SyncError::Failed(PlatformError::Rejected {
                message: None,
                status: 503,
            }),
        ),
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/sync/projects/agentty/mcp-token"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        assert_eq!(
            client.mint_sync_mcp_token(&token(), "agentty").await,
            Err(expected)
        );
    }
}

#[tokio::test]
async fn edits_task_links_sends_valid_payloads_and_ignores_empty() {
    // Arrange
    let server = MockServer::start().await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");
    let claim = ClaimId::new(CLAIM.to_string());

    // Act & Assert: empty updates perform no HTTP request.
    client
        .edit_sync_task_links(&token(), &task_ref(), &claim, &[], &[])
        .await
        .expect("empty links should succeed");

    // Act & Assert: combined add (labeled + unlabeled) and remove request.
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/tasks/12/links"))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .and(body_json(json!({
            "claim_id": CLAIM,
            "add": [
                { "label": "branch", "target": "wt/fix-relay" },
                { "target": "https://example.com/spec" },
                { "label": "pr", "target": "https://github.com/agentty-xyz/agentty/pull/1" }
            ],
            "remove": ["wt/old"]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "task": {
                "number": 12,
                "project": "agentty",
                "title": "Fix",
                "milestone": { "number": 1, "title": "M1", "goal": "" }
            }
        })))
        .mount(&server)
        .await;
    let links = vec![
        SyncTaskLink::branch("wt/fix-relay"),
        SyncTaskLink {
            label: None,
            target: "https://example.com/spec".to_string(),
        },
        SyncTaskLink::pull_request("https://github.com/agentty-xyz/agentty/pull/1"),
    ];
    client
        .edit_sync_task_links(
            &token(),
            &task_ref(),
            &claim,
            &links,
            &["wt/old".to_string()],
        )
        .await
        .expect("combined link edit should succeed");

    // Act & Assert: add-only omits `remove`.
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/tasks/12/links"))
        .and(body_json(json!({
            "claim_id": CLAIM,
            "add": [{ "label": "branch", "target": "wt/fix-relay" }]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "task": {} })))
        .mount(&server)
        .await;
    client
        .edit_sync_task_links(
            &token(),
            &task_ref(),
            &claim,
            &[SyncTaskLink::branch("wt/fix-relay")],
            &[],
        )
        .await
        .expect("add-only link edit should succeed");

    // Act & Assert: remove-only omits `add`.
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/tasks/12/links"))
        .and(body_json(json!({
            "claim_id": CLAIM,
            "remove": ["wt/old"]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "task": {} })))
        .mount(&server)
        .await;
    client
        .edit_sync_task_links(&token(), &task_ref(), &claim, &[], &["wt/old".to_string()])
        .await
        .expect("remove-only link edit should succeed");
}

#[tokio::test]
async fn rejects_invalid_task_links_locally_and_maps_error_answers() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let client = HttpPlatformClient::new(&server.uri()).expect("client");
    let claim = ClaimId::new(CLAIM.to_string());
    let too_many_add = (1..=6)
        .map(|index| SyncTaskLink::branch(format!("wt/branch-{index}")))
        .collect::<Vec<_>>();
    let too_many_remove = (1..=6)
        .map(|index| format!("wt/branch-{index}"))
        .collect::<Vec<_>>();

    // Act & Assert: contract violations are rejected locally before network
    // I/O.
    for result in [
        client
            .edit_sync_task_links(&token(), &task_ref(), &claim, &too_many_add, &[])
            .await,
        client
            .edit_sync_task_links(&token(), &task_ref(), &claim, &[], &too_many_remove)
            .await,
        client
            .edit_sync_task_links(
                &token(),
                &task_ref(),
                &claim,
                &[SyncTaskLink::branch("   ")],
                &[],
            )
            .await,
        client
            .edit_sync_task_links(&token(), &task_ref(), &claim, &[], &[String::new()])
            .await,
        client
            .edit_sync_task_links(
                &token(),
                &SyncTaskRef {
                    number: 12,
                    project: "a/b".to_string(),
                },
                &claim,
                &[SyncTaskLink::branch("wt/a")],
                &[],
            )
            .await,
    ] {
        assert_eq!(
            result,
            Err(SyncError::Failed(PlatformError::InvalidRequest))
        );
    }
    server.verify().await;

    // Act & Assert: HTTP errors map to SyncError variants.
    for (status, body, expected) in [
        (409, json!({ "error": "claim_lost" }), SyncError::ClaimLost),
        (
            409,
            json!({ "error": "task_closed" }),
            SyncError::TaskClosed,
        ),
        (
            403,
            json!({ "error": "sync_disabled" }),
            SyncError::SyncDisabled,
        ),
        (
            422,
            json!({ "error": "invalid_request", "message": "Invalid link target" }),
            SyncError::Failed(PlatformError::Rejected {
                message: Some("Invalid link target".to_string()),
                status: 422,
            }),
        ),
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/sync/projects/agentty/tasks/12/links"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        assert_eq!(
            client
                .edit_sync_task_links(
                    &token(),
                    &task_ref(),
                    &claim,
                    &[SyncTaskLink::branch("wt/fix-relay")],
                    &[],
                )
                .await,
            Err(expected)
        );
    }
}
