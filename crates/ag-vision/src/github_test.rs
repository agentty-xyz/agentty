//! Tests of the token client against a local fake GitHub: what it reads,
//! the review it posts, the marked review it finds, and how it classifies
//! GitHub's refusals.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::github::{
    Author, ClientError, Diff, GithubClient, GithubError, MockPullRequestHost, PostedReview,
    PullRequest, PullRequestHost, PullRequestRef, ReviewEvent,
};
use crate::render::{HeadSha, with_head_marker};

/// The token the fake GitHub expects.
const TOKEN: &str = "test-token";
/// The head commit of the sample pull request.
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
/// Another commit of the sample pull request.
const OTHER_HEAD: &str = "89abcdef0123456789abcdef0123456789abcdef";
/// The login the sample program posts under.
const REVIEWER: &str = "review-bot[bot]";
/// The route of the sample pull request.
const PULL_ROUTE: &str = "/repos/octo-org/widgets/pulls/7";
/// The route of the sample pull request's reviews.
const REVIEWS_ROUTE: &str = "/repos/octo-org/widgets/pulls/7/reviews";

fn head() -> HeadSha {
    HeadSha::parse(HEAD).expect("a commit hash")
}

fn target() -> PullRequestRef {
    PullRequestRef {
        number: 7,
        owner: "octo-org".to_owned(),
        repository: "widgets".to_owned(),
    }
}

fn client(server: &MockServer) -> GithubClient {
    GithubClient::new(&server.uri(), TOKEN).expect("a valid API URL")
}

/// Returns GitHub's answer for the sample pull request with `head` and
/// `base` as its ends' repositories and `user` as its author.
fn pull_request_json(head_repository: &Value, base_repository: &Value, user: &Value) -> Value {
    json!({
        "base": { "repo": base_repository, "sha": OTHER_HEAD },
        "body": "Adds a widget.",
        "draft": true,
        "head": { "repo": head_repository, "sha": HEAD.to_ascii_uppercase() },
        "number": 7,
        "state": "open",
        "title": "Add a widget",
        "user": user,
    })
}

fn repository(full_name: &str) -> Value {
    json!({ "full_name": full_name })
}

fn person() -> Value {
    json!({ "login": "octocat", "type": "User" })
}

/// Returns a review on `commit` by `login` with `body`.
fn review(id: u64, login: &str, commit: &str, body: &str) -> Value {
    json!({
        "body": body,
        "commit_id": commit,
        "html_url": format!("https://github.example/octo-org/widgets/pull/7#review-{id}"),
        "id": id,
        "state": "COMMENTED",
        "user": { "login": login, "type": "Bot" },
    })
}

/// Returns a review of [`HEAD`] by [`REVIEWER`] that is not the marked one.
fn unmarked_review(id: u64) -> Value {
    review(id, REVIEWER, HEAD, "## Review\n\n- None")
}

/// Mounts an answer of `status` with `headers` and `body` to every request.
async fn refusing_server(status: u16, headers: &[(&str, &str)], body: &str) -> MockServer {
    let server = MockServer::start().await;
    let mut response = ResponseTemplate::new(status).set_body_string(body);
    for (name, value) in headers {
        response = response.insert_header(*name, *value);
    }
    Mock::given(method("GET"))
        .respond_with(response)
        .mount(&server)
        .await;

    server
}

/// Returns the error reading the sample pull request from `server` answers.
async fn read_error(server: &MockServer) -> GithubError {
    client(server)
        .pull_request(&target())
        .await
        .expect_err("GitHub refuses the request")
}

#[tokio::test]
async fn reads_the_pull_request_with_the_token() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PULL_ROUTE))
        .and(header("authorization", "Bearer test-token"))
        .and(header("accept", "application/vnd.github+json"))
        .and(header("x-github-api-version", "2022-11-28"))
        .and(header("user-agent", "agentty-vision"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pull_request_json(
            &repository("octo-org/widgets"),
            &repository("Octo-Org/Widgets"),
            &person(),
        )))
        .expect(1)
        .mount(&server)
        .await;

    // Act
    let pull_request = client(&server).pull_request(&target()).await;

    // Assert
    assert_eq!(
        pull_request.expect("the pull request"),
        PullRequest {
            author: Some(Author {
                bot: false,
                login: "octocat".to_owned(),
            }),
            description: "Adds a widget.".to_owned(),
            draft: true,
            from_fork: false,
            head_sha: head(),
            open: true,
            title: "Add a widget".to_owned(),
        }
    );
}

#[tokio::test]
async fn reads_a_pull_request_with_no_description_by_a_bot() {
    // Arrange
    let server = MockServer::start().await;
    let mut answer = pull_request_json(
        &repository("octo-org/widgets"),
        &repository("octo-org/widgets"),
        &json!({ "login": "deps[bot]", "type": "Bot" }),
    );
    answer["body"] = Value::Null;
    answer["state"] = json!("closed");
    answer.as_object_mut().expect("an object").remove("draft");
    Mock::given(path(PULL_ROUTE))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer))
        .mount(&server)
        .await;

    // Act
    let pull_request = client(&server)
        .pull_request(&target())
        .await
        .expect("the pull request");

    // Assert
    assert_eq!(
        pull_request.author,
        Some(Author {
            bot: true,
            login: "deps[bot]".to_owned(),
        })
    );
    assert_eq!(pull_request.description, "");
    assert!(!pull_request.draft);
    assert!(!pull_request.open);
}

#[tokio::test]
async fn a_head_in_another_or_a_deleted_repository_is_from_a_fork() {
    for (head_repository, base_repository) in [
        (
            repository("someone/widgets"),
            repository("octo-org/widgets"),
        ),
        (Value::Null, repository("octo-org/widgets")),
        (repository("octo-org/widgets"), Value::Null),
    ] {
        // Arrange
        let server = MockServer::start().await;
        Mock::given(path(PULL_ROUTE))
            .respond_with(ResponseTemplate::new(200).set_body_json(pull_request_json(
                &head_repository,
                &base_repository,
                &Value::Null,
            )))
            .mount(&server)
            .await;

        // Act
        let pull_request = client(&server)
            .pull_request(&target())
            .await
            .expect("the pull request");

        // Assert
        assert!(
            pull_request.from_fork,
            "{head_repository} into {base_repository}"
        );
        assert_eq!(pull_request.author, None);
    }
}

#[tokio::test]
async fn keeps_the_path_of_an_enterprise_api_url() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(path(format!("/api/v3{PULL_ROUTE}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(pull_request_json(
            &repository("octo-org/widgets"),
            &repository("octo-org/widgets"),
            &person(),
        )))
        .expect(1)
        .mount(&server)
        .await;
    let client =
        GithubClient::new(&format!("{}/api/v3/", server.uri()), TOKEN).expect("a valid API URL");

    // Act
    let pull_request = client.pull_request(&target()).await;

    // Assert
    assert!(pull_request.is_ok());
}

#[tokio::test]
async fn percent_encodes_the_owner_and_the_repository() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(path("/repos/octo%2Forg/wid%3Fgets/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pull_request_json(
            &repository("octo-org/widgets"),
            &repository("octo-org/widgets"),
            &person(),
        )))
        .expect(1)
        .mount(&server)
        .await;
    let pull_request = PullRequestRef {
        number: 7,
        owner: "octo/org".to_owned(),
        repository: "wid?gets".to_owned(),
    };

    // Act
    let read = client(&server).pull_request(&pull_request).await;

    // Assert
    assert!(read.is_ok());
}

#[tokio::test]
async fn refuses_a_head_that_is_not_a_commit_hash() {
    // Arrange
    let server = MockServer::start().await;
    let mut answer = pull_request_json(
        &repository("octo-org/widgets"),
        &repository("octo-org/widgets"),
        &person(),
    );
    answer["head"]["sha"] = json!("--> visible text");
    Mock::given(path(PULL_ROUTE))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer))
        .mount(&server)
        .await;

    // Act
    let error = read_error(&server).await;

    // Assert
    assert!(matches!(error, GithubError::Malformed { .. }), "{error}");
    assert!(!error.is_transient());
}

#[tokio::test]
async fn an_answer_that_is_not_the_expected_json_is_malformed() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(path(PULL_ROUTE))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
        .mount(&server)
        .await;

    // Act
    let error = read_error(&server).await;

    // Assert
    assert!(matches!(error, GithubError::Malformed { .. }), "{error}");
    assert!(
        error
            .to_string()
            .starts_with("GitHub's answer to read the pull request could not be read:")
    );
}

#[tokio::test]
async fn reads_the_diff() {
    // Arrange
    let server = MockServer::start().await;
    let diff = "diff --git a/src/lib.rs b/src/lib.rs\n+pub fn widget() {}\n";
    Mock::given(method("GET"))
        .and(path(PULL_ROUTE))
        .and(header("accept", "application/vnd.github.diff"))
        .and(header("authorization", "Bearer test-token"))
        .respond_with(ResponseTemplate::new(200).set_body_string(diff))
        .expect(1)
        .mount(&server)
        .await;

    // Act
    let read = client(&server).diff(&target()).await;

    // Assert
    assert_eq!(read.expect("the diff"), Diff::Text(diff.to_owned()));
}

#[tokio::test]
async fn a_diff_github_will_not_render_is_too_large() {
    // Arrange
    let server = refusing_server(
        406,
        &[],
        r#"{"message":"Sorry, the diff exceeded the maximum number of lines"}"#,
    )
    .await;

    // Act
    let read = client(&server).diff(&target()).await;

    // Assert
    assert_eq!(read.expect("an answer"), Diff::TooLarge);
}

#[tokio::test]
async fn a_server_error_on_the_diff_is_transient() {
    // Arrange
    let server = refusing_server(502, &[], "").await;

    // Act
    let error = client(&server)
        .diff(&target())
        .await
        .expect_err("GitHub fails");

    // Assert
    assert!(
        matches!(error, GithubError::Refused { status: 502, .. }),
        "{error}"
    );
    assert!(error.is_transient());
}

#[tokio::test]
async fn finds_the_marked_review_by_the_reviewer_on_the_head_across_pages() {
    // Arrange
    let server = MockServer::start().await;
    let marked = with_head_marker("## Review", &head());
    let other_marked = with_head_marker("## Review", &HeadSha::parse(OTHER_HEAD).expect("a hash"));
    let mut first_page: Vec<Value> = vec![
        review(1, "octocat", HEAD, &marked),
        review(2, REVIEWER, OTHER_HEAD, &marked),
        review(3, REVIEWER, HEAD, &other_marked),
        json!({ "commit_id": null, "html_url": "https://github.example/r/4", "id": 4, "user": null, "body": marked }),
    ];
    first_page.extend((5..=100).map(unmarked_review));
    Mock::given(method("GET"))
        .and(path(REVIEWS_ROUTE))
        .and(query_param("per_page", "100"))
        .and(query_param("page", "1"))
        .and(header("authorization", "Bearer test-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(first_page))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(REVIEWS_ROUTE))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![
            unmarked_review(101),
            review(
                102,
                &REVIEWER.to_ascii_uppercase(),
                &HEAD.to_ascii_uppercase(),
                &format!("{marked}\r\n"),
            ),
            review(103, REVIEWER, HEAD, &marked),
        ]))
        .expect(1)
        .mount(&server)
        .await;

    // Act
    let found = client(&server)
        .marked_review(&target(), &head(), REVIEWER)
        .await;

    // Assert
    assert_eq!(
        found.expect("the reviews"),
        Some(PostedReview {
            id: 102,
            url: "https://github.example/octo-org/widgets/pull/7#review-102".to_owned(),
        })
    );
}

#[tokio::test]
async fn finds_no_marked_review_once_a_page_is_short() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(path(REVIEWS_ROUTE))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(vec![unmarked_review(1), json!({ "body": null, "commit_id": HEAD, "html_url": "https://github.example/r/2", "id": 2, "user": { "login": REVIEWER, "type": "Bot" } })]),
        )
        .expect(1)
        .mount(&server)
        .await;

    // Act
    let found = client(&server)
        .marked_review(&target(), &head(), REVIEWER)
        .await;

    // Assert
    assert_eq!(found.expect("the reviews"), None);
}

#[tokio::test]
async fn stops_looking_for_a_marked_review_after_thirty_pages() {
    // Arrange
    let server = MockServer::start().await;
    let full_page: Vec<Value> = (1..=100).map(unmarked_review).collect();
    Mock::given(path(REVIEWS_ROUTE))
        .respond_with(ResponseTemplate::new(200).set_body_json(full_page))
        .expect(30)
        .mount(&server)
        .await;

    // Act
    let found = client(&server)
        .marked_review(&target(), &head(), REVIEWER)
        .await;

    // Assert
    assert_eq!(found.expect("the reviews"), None);
}

#[tokio::test]
async fn posts_a_marked_review_of_the_head_as_its_event() {
    for (event, name) in [
        (ReviewEvent::Comment, "COMMENT"),
        (ReviewEvent::Approve, "APPROVE"),
    ] {
        // Arrange
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(REVIEWS_ROUTE))
            .and(header("authorization", "Bearer test-token"))
            .and(header("accept", "application/vnd.github+json"))
            .and(body_json(json!({
                "body": format!("## Review\n\n<!-- agentty-vision head {HEAD} -->"),
                "commit_id": HEAD,
                "event": name,
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(review(9, REVIEWER, HEAD, "ignored")),
            )
            .expect(1)
            .mount(&server)
            .await;

        // Act
        let posted = client(&server)
            .post_review(&target(), &head(), "## Review", event)
            .await;

        // Assert
        assert_eq!(
            posted.expect("the posted review"),
            PostedReview {
                id: 9,
                url: "https://github.example/octo-org/widgets/pull/7#review-9".to_owned(),
            }
        );
    }
}

#[test]
fn a_review_comments_unless_told_to_approve() {
    // Arrange, Act, Assert
    assert_eq!(ReviewEvent::default(), ReviewEvent::Comment);
}

#[tokio::test]
async fn a_refused_review_post_is_not_transient() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(422).set_body_string(
            r#"{"message":"GitHub Actions is not permitted to approve pull requests."}"#,
        ))
        .mount(&server)
        .await;

    // Act
    let error = client(&server)
        .post_review(&target(), &head(), "## Review", ReviewEvent::Approve)
        .await
        .expect_err("GitHub refuses the review");

    // Assert
    assert!(
        matches!(error, GithubError::Refused { status: 422, .. }),
        "{error}"
    );
    assert!(!error.is_transient());
    assert_eq!(error.to_string(), "GitHub answered 422 to post the review");
}

#[tokio::test]
async fn too_many_requests_is_a_rate_limit() {
    // Arrange
    let server = refusing_server(429, &[("retry-after", "30")], "").await;

    // Act
    let error = read_error(&server).await;

    // Assert
    assert!(
        matches!(
            error,
            GithubError::RateLimited {
                retry_after: Some(wait),
                status: 429,
                ..
            } if wait == Duration::from_secs(30)
        ),
        "{error}"
    );
    assert!(error.is_transient());
    assert_eq!(
        error.rate_limit_wait(UNIX_EPOCH),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        error.to_string(),
        "GitHub rate-limited read the pull request with 429"
    );
}

#[tokio::test]
async fn a_forbidden_answer_with_rate_limit_headers_is_a_rate_limit() {
    for headers in [[("x-ratelimit-remaining", "0")], [("retry-after", "soon")]] {
        // Arrange
        let server = refusing_server(403, &headers, "").await;

        // Act
        let error = read_error(&server).await;

        // Assert
        assert!(
            matches!(
                error,
                GithubError::RateLimited {
                    resets_at: None,
                    retry_after: None,
                    status: 403,
                    ..
                }
            ),
            "{error}"
        );
        assert_eq!(
            error.rate_limit_wait(UNIX_EPOCH),
            Some(Duration::from_secs(60))
        );
    }
}

#[tokio::test]
async fn a_spent_rate_limit_window_waits_until_it_resets() {
    // Arrange
    let server = refusing_server(
        403,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1000"),
        ],
        "",
    )
    .await;
    let resets = UNIX_EPOCH + Duration::from_secs(1_000);

    // Act
    let error = read_error(&server).await;

    // Assert
    assert!(
        matches!(
            error,
            GithubError::RateLimited {
                resets_at: Some(at),
                retry_after: None,
                ..
            } if at == resets
        ),
        "{error}"
    );
    assert_eq!(
        error.rate_limit_wait(resets - Duration::from_secs(600)),
        Some(Duration::from_secs(600))
    );
    assert_eq!(
        error.rate_limit_wait(resets + Duration::from_secs(5)),
        Some(Duration::ZERO)
    );
}

#[tokio::test]
async fn a_forbidden_answer_with_the_secondary_limit_message_is_a_rate_limit() {
    // Arrange
    let server = refusing_server(
        403,
        &[
            ("x-ratelimit-remaining", "41"),
            ("x-ratelimit-reset", "1000"),
        ],
        r#"{"message":"You have exceeded a secondary Rate Limit."}"#,
    )
    .await;

    // Act
    let error = read_error(&server).await;

    // Assert
    assert!(
        matches!(
            error,
            GithubError::RateLimited {
                resets_at: None,
                status: 403,
                ..
            }
        ),
        "{error}"
    );
    assert_eq!(
        error.rate_limit_wait(UNIX_EPOCH),
        Some(Duration::from_secs(60))
    );
}

#[tokio::test]
async fn other_client_errors_are_refusals_that_are_not_transient() {
    for status in [403, 404] {
        // Arrange
        let server = refusing_server(
            status,
            &[],
            r#"{"message":"Resource not accessible by integration"}"#,
        )
        .await;

        // Act
        let error = read_error(&server).await;

        // Assert
        assert!(
            matches!(error, GithubError::Refused { status: refused, .. } if refused == status),
            "{error}"
        );
        assert!(!error.is_transient());
        assert_eq!(error.rate_limit_wait(UNIX_EPOCH), None);
    }
}

#[tokio::test]
async fn an_unreachable_github_is_transient() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = listener.local_addr().expect("its address");
    drop(listener);
    let client = GithubClient::new(&format!("http://{address}"), TOKEN).expect("a valid API URL");

    // Act
    let error = client.diff(&target()).await.expect_err("nothing listens");

    // Assert
    assert!(matches!(error, GithubError::Unreachable { .. }), "{error}");
    assert!(error.is_transient());
    assert!(
        error
            .to_string()
            .starts_with("GitHub could not be reached to read the pull request's diff:")
    );
}

#[tokio::test]
async fn an_answer_cut_short_is_unreachable() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = listener.local_addr().expect("its address");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a connection");
        let mut request = [0_u8; 4_096];
        let _ = stream.read(&mut request).expect("the request");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\ndiff --git")
            .expect("a partial answer");
    });
    let client = GithubClient::new(&format!("http://{address}"), TOKEN).expect("a valid API URL");

    // Act
    let error = client
        .diff(&target())
        .await
        .expect_err("the answer ends early");
    server.join().expect("the server ends");

    // Assert
    assert!(matches!(error, GithubError::Unreachable { .. }), "{error}");
}

#[test]
fn refuses_an_api_url_that_is_not_http() {
    for api_url in [
        "not a url",
        "ftp://github.example",
        "mailto:octocat@github.example",
    ] {
        // Act
        let error = GithubClient::new(api_url, TOKEN).err();

        // Assert
        assert!(
            matches!(&error, Some(ClientError::InvalidApiUrl(url)) if url == api_url),
            "{api_url}"
        );
        assert_eq!(
            error.map(|error| error.to_string()),
            Some(format!(
                "the GitHub API URL `{api_url}` is not an http or https URL"
            ))
        );
    }
}

#[tokio::test]
async fn the_port_has_a_fake_for_programs_to_test_with() {
    // Arrange
    let mut host = MockPullRequestHost::new();
    host.expect_marked_review().returning(|_, _, _| Ok(None));

    // Act
    let found = host.marked_review(&target(), &head(), REVIEWER).await;

    // Assert
    assert_eq!(found.expect("an answer"), None);
}
