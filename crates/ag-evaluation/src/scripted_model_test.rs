use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::scripted_model::{ScriptedModel, ScriptedReply};

/// Posts `body` to the server at `base_url` over a plain connection and
/// returns the status and the JSON response.
async fn post(base_url: &str, body: &Value) -> (u16, Value) {
    let address = base_url.trim_start_matches("http://");
    let body = body.to_string();
    let mut stream = TcpStream::connect(address)
        .await
        .expect("the server should accept");
    let request = format!(
        "POST /chat/completions HTTP/1.1\r\nHost: {address}\r\nContent-Type: \
         application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("the request should send");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("the server should answer");
    let (head, payload) = response
        .split_once("\r\n\r\n")
        .expect("the response has a head");
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("the head has a status");

    (
        status,
        serde_json::from_str(payload).expect("the body is JSON"),
    )
}

#[tokio::test]
async fn replies_come_in_order_and_the_last_one_repeats() {
    // Arrange
    let (model, base_url) = ScriptedModel::serve(vec![
        ScriptedReply::text("first", 10, 0),
        ScriptedReply::text("second", 10, 0),
    ])
    .await
    .expect("the loopback port should bind");

    // Act
    let mut statuses = Vec::new();
    let mut contents = Vec::new();
    for round in 0..3 {
        let (status, body) = post(&base_url, &json!({"round": round})).await;
        statuses.push(status);
        contents.push(body["choices"][0]["message"]["content"].clone());
    }

    // Assert
    assert_eq!(statuses, [200, 200, 200]);
    assert_eq!(contents, [json!("first"), json!("second"), json!("second")]);
    assert_eq!(
        model.requests(),
        [
            json!({"round": 0}),
            json!({"round": 1}),
            json!({"round": 2})
        ]
    );
}

#[tokio::test]
async fn an_exhausted_script_answers_with_an_error() {
    // Arrange
    let (model, base_url) = ScriptedModel::serve(Vec::new())
        .await
        .expect("the loopback port should bind");

    // Act
    let (status, body) = post(&base_url, &json!({})).await;

    // Assert
    assert_eq!(status, 500);
    assert_eq!(body["error"]["message"], "no scripted reply");
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn an_error_reply_keeps_its_status_and_a_bad_status_becomes_a_server_error() {
    // Arrange
    let (_model, base_url) = ScriptedModel::serve(vec![
        ScriptedReply::error(429, "slow down"),
        ScriptedReply::error(42, "not a status"),
    ])
    .await
    .expect("the loopback port should bind");

    // Act
    let (rate_limited, limited_body) = post(&base_url, &json!({})).await;
    let (invalid, _) = post(&base_url, &json!({})).await;

    // Assert
    assert_eq!(rate_limited, 429);
    assert_eq!(limited_body["error"]["message"], "slow down");
    assert_eq!(invalid, 500);
}

#[tokio::test]
async fn a_delayed_reply_waits_before_it_answers() {
    // Arrange
    let delay = Duration::from_millis(50);
    let (_model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::text("late", 10, 0).after(delay)])
            .await
            .expect("the loopback port should bind");
    let started = Instant::now();

    // Act
    let (status, _) = post(&base_url, &json!({})).await;

    // Assert
    assert_eq!(status, 200);
    assert!(started.elapsed() >= delay);
}

#[tokio::test]
async fn a_poisoned_lock_is_read_through() {
    // Arrange
    let (model, base_url) = ScriptedModel::serve(vec![ScriptedReply::text("ok", 10, 0)])
        .await
        .expect("the loopback port should bind");
    let poisoner = Arc::clone(&model);
    let _ = thread::spawn(move || {
        let _guard = poisoner.requests.lock();
        "poison".parse::<u8>().expect("poison the request log");
    })
    .join();

    // Act
    let (status, _) = post(&base_url, &json!({"after": "poison"})).await;

    // Assert
    assert_eq!(status, 200);
    assert_eq!(model.requests(), [json!({"after": "poison"})]);
}

#[test]
fn replies_report_their_usage_and_carry_a_tool_call_or_an_answer() {
    // Arrange
    let call = ScriptedReply::tool_call("lookup", &json!({"topic": "ports"}), 120, 20);
    let answer = ScriptedReply::answer(&json!({"summary": "done"}), 180, 100);

    // Act
    let tool_call = &call.body["choices"][0];
    let message = &answer.body["choices"][0]["message"];

    // Assert
    assert_eq!(call.status, 200);
    assert_eq!(tool_call["finish_reason"], "tool_calls");
    assert_eq!(
        tool_call["message"]["tool_calls"][0]["function"],
        json!({"name": "lookup", "arguments": r#"{"topic":"ports"}"#})
    );
    assert_eq!(call.body["usage"]["completion_tokens"], 40);
    assert_eq!(
        call.body["usage"]["prompt_tokens_details"]["cached_tokens"],
        20
    );
    assert_eq!(answer.body["choices"][0]["finish_reason"], "stop");
    assert_eq!(message["content"], r#"{"summary":"done"}"#);
    assert_eq!(answer.body["usage"]["total_tokens"], 480);
}
