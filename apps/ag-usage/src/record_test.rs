//! Tests of reading one run's records.

use std::io::{self, BufReader, Read};

use serde_json::{Value, json};

use crate::record::{Claim, Kind, Run, Unreadable, read};
use crate::test_support::{
    MODEL, START_MS, TestResult, answer, at, call, given, lines, response, usage,
};

/// Reads the run that `records` make up.
fn run(records: &[Value]) -> Result<Run, Unreadable> {
    read(lines(records).as_bytes())
}

/// Returns the numbers and projects of the claims that a run with the call
/// `name` of `input`, answered with `text`, bears.
fn claims(name: &str, input: &Value, text: &str) -> Result<Vec<Claim>, Unreadable> {
    let records = [
        response("r1", 1, &json!([call("c1", name, input)])),
        answer("c1", 2, text),
    ];

    Ok(run(&records)?.claims)
}

/// Returns the claim on `number` in `project`.
fn claim(number: u64, project: Option<&str>) -> Claim {
    Claim {
        number,
        project: project.map(str::to_owned),
    }
}

/// A file that fails when it is read.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("broken disk"))
    }
}

#[test]
fn the_name_of_a_file_tells_its_run() {
    // Arrange
    let session = "0a1b2c3d-0000-4000-8000-00000000000f";

    // Act and assert
    assert_eq!(Kind::of(session), Some((Kind::Session, session)));
    assert_eq!(Kind::of("agent-a1"), Some((Kind::Helper, "a1")));
    for other in [
        "journal",
        "0a1b2c3d-0000-4000-8000-00000000000z",
        "0a1b2c3d00000-4000-8000-00000000000f",
    ] {
        assert_eq!(Kind::of(other), None, "{other}");
    }
}

#[test]
fn the_records_of_one_response_count_once() -> TestResult {
    // Arrange
    let records = [
        given(0, "Do it"),
        response("r1", 10, &json!([{ "type": "thinking" }])),
        response("r1", 12, &json!([{ "text": "Done", "type": "text" }])),
        response("r2", 20, &json!([])),
    ];

    // Act
    let run = run(&records)?;

    // Assert
    let ids: Vec<&str> = run.responses.iter().map(|one| one.id.as_str()).collect();
    assert_eq!(ids, ["r1", "r2"]);
    assert_eq!(run.responses[0].model, MODEL);
    assert_eq!(run.responses[0].tokens.output, 5);
    assert_eq!(
        run.responses[0].work,
        [(START_MS, START_MS + 10_000), (START_MS, START_MS + 12_000)]
    );
    assert_eq!(run.start_ms, START_MS);
    assert_eq!(run.last_ms, START_MS + 20_000);

    Ok(())
}

#[test]
fn a_tool_call_is_work_unless_it_waits_for_a_person() -> TestResult {
    // Arrange
    let tools = json!([
        call("c1", "Bash", &json!({ "command": "true" })),
        call("c2", "AskUserQuestion", &json!({})),
    ]);
    let records = [
        response("r1", 10, &tools),
        answer("c1", 15, "ok"),
        answer("c2", 50, "yes"),
        answer("unknown", 51, "ok"),
    ];

    // Act
    let run = run(&records)?;

    // Assert
    assert_eq!(
        run.responses[0].work,
        [(START_MS + 10_000, START_MS + 15_000)]
    );

    Ok(())
}

#[test]
fn the_wait_after_the_end_of_a_turn_is_no_work() -> TestResult {
    // Arrange
    let mut last = response("r1", 10, &json!([]));
    last["message"]["stop_reason"] = json!("end_turn");
    let records = [
        given(0, "Do it"),
        last,
        response("r2", 900, &json!([])),
        given(910, "Go on"),
        response("r3", 920, &json!([])),
    ];

    // Act
    let run = run(&records)?;

    // Assert
    let work: Vec<&[(u64, u64)]> = run.responses.iter().map(|one| &one.work[..]).collect();
    assert_eq!(
        work,
        [
            &[(START_MS, START_MS + 10_000)][..],
            &[],
            &[(START_MS + 910_000, START_MS + 920_000)],
        ]
    );

    Ok(())
}

#[test]
fn a_response_no_model_gave_is_left_out() -> TestResult {
    // Arrange
    let mut synthetic = response("r1", 1, &json!([]));
    synthetic["message"]["model"] = json!("<synthetic>");

    // Act
    let run = run(&[synthetic])?;

    // Assert
    assert!(run.responses.is_empty());

    Ok(())
}

#[test]
fn a_call_that_bears_a_claim_names_its_task() -> TestResult {
    // Arrange
    let held = json!({ "claim_id": "clm", "number": 7 });
    let held_elsewhere = json!({ "claim_id": "clm", "number": 7, "project": "atlas" });
    let number = json!({ "number": 7 });
    let created = json!({ "claim": true, "title": "Add it" });

    // Act and assert
    for (name, input, text, expected) in [
        ("mcp__sync__add_note", &held, "Noted", vec![claim(7, None)]),
        (
            "mcp__sync__add_note",
            &held_elsewhere,
            "In project atlas:\nNoted",
            vec![claim(7, Some("atlas"))],
        ),
        (
            "mcp__sync__add_note",
            &held,
            "In project atlas:\nNoted",
            vec![claim(7, Some("atlas"))],
        ),
        (
            "mcp__sync__claim_task",
            &number,
            "You hold #7",
            vec![claim(7, None)],
        ),
        (
            "mcp__sync__create_task",
            &created,
            "In project acme:\nCreated #12 Add it",
            vec![claim(12, Some("acme"))],
        ),
        ("mcp__sync__get_task", &number, "#7 Add it", vec![]),
        ("mcp__sync__create_task", &number, "Created #12", vec![]),
        (
            "mcp__sync__add_note",
            &json!({ "claim_id": "clm" }),
            "Refused",
            vec![],
        ),
        ("mcp__sync", &held, "", vec![]),
        ("add_note", &held, "", vec![]),
    ] {
        assert_eq!(claims(name, input, text)?, expected, "{name} {input}");
    }

    Ok(())
}

#[test]
fn a_refused_call_takes_no_claim_but_one_with_a_claim_still_names_its_task() -> TestResult {
    // Arrange
    let refused = |name: &str, input: &Value| -> Result<(Vec<Claim>, Vec<Claim>), Unreadable> {
        let mut refusal = answer("c1", 2, "#7 is held by someone else");
        refusal["message"]["content"][0]["is_error"] = json!(true);
        let records = [
            response("r1", 1, &json!([call("c1", name, input)])),
            refusal,
        ];

        let run = run(&records)?;

        Ok((run.claims, run.refused))
    };

    // Act
    let taken = refused("mcp__sync__claim_task", &json!({ "number": 7 }))?;
    let held = refused(
        "mcp__sync__finish_task",
        &json!({ "claim_id": "clm", "number": 7 }),
    )?;

    // Assert
    let created = refused("mcp__sync__create_task", &json!({ "claim": true }))?;
    assert_eq!(taken, (vec![], vec![claim(7, None)]));
    assert_eq!(held, (vec![claim(7, None)], vec![]));
    assert_eq!(created, (vec![], vec![]));

    Ok(())
}

#[test]
fn only_a_claim_refused_before_the_first_one_held_may_have_counted() -> TestResult {
    // Arrange
    let mut records = Vec::new();
    for (second, (id, number, is_refused)) in
        (1..).zip([("c1", 7, true), ("c2", 8, false), ("c3", 9, true)])
    {
        let calls = json!([call(
            id,
            "mcp__sync__claim_task",
            &json!({ "number": number })
        )]);
        let mut answered = answer(id, second, "Answered");
        answered["message"]["content"][0]["is_error"] = json!(is_refused);
        records.extend([response(id, second, &calls), answered]);
    }

    // Act
    let run = run(&records)?;

    // Assert
    assert_eq!(run.claims, [claim(8, None)]);
    assert_eq!(run.refused, [claim(7, None)]);

    Ok(())
}

#[test]
fn a_call_without_an_answer_yet_names_its_task() -> TestResult {
    // Arrange
    let calls = |id: &str, name: &str, input: &Value| json!([call(id, name, input)]);
    let records = [
        response(
            "r1",
            1,
            &calls("c1", "mcp__sync__claim_task", &json!({ "number": 9 })),
        ),
        response(
            "r2",
            2,
            &calls("c2", "mcp__sync__claim_task", &json!({ "number": 8 })),
        ),
        response(
            "r3",
            3,
            &calls("c3", "mcp__sync__create_task", &json!({ "claim": true })),
        ),
        response("r4", 4, &calls("c4", "Bash", &json!({}))),
        response(
            "r5",
            5,
            &calls("c5", "mcp__sync__claim_task", &json!({ "number": 3 })),
        ),
        answer("c5", 6, "You hold #3"),
    ];

    // Act
    let run = run(&records)?;

    // Assert
    assert_eq!(run.claims, [claim(9, None), claim(8, None), claim(3, None)]);

    Ok(())
}

#[test]
fn an_answer_of_plain_text_or_of_no_text_is_read() -> TestResult {
    // Arrange
    let created = |content: &Value| {
        let mut created = answer("c1", 2, "");
        created["message"]["content"][0]["content"] = content.clone();
        let calls = json!([call("c1", "mcp__s__create_task", &json!({ "claim": true }))]);

        run(&[response("r1", 1, &calls), created])
    };

    // Act
    let plain = created(&json!("Created #12"))?;
    let missing = created(&Value::Null).map(|run| run.claims);

    // Assert
    assert_eq!(plain.claims, [claim(12, None)]);
    assert_eq!(
        missing.map_err(|error| error.to_string()),
        Err("line 2: an answer of create_task that names no task".to_owned())
    );

    Ok(())
}

#[test]
fn the_brief_is_the_first_text_that_is_not_added_by_the_program() -> TestResult {
    // Arrange
    let mut added = given(0, "Sync task: #1");
    added["isMeta"] = json!(true);
    let brief =
        "Build it.\n  Sync task: #12\nSync task: #<number>\nSee Sync task: #13\nSync task: #14 too";
    let parts = json!({
        "message": { "content": [{ "text": brief, "type": "text" }] },
        "timestamp": at(1),
        "type": "user",
    });

    // Act
    let run = run(&[added, parts, given(2, "Sync task: #15")])?;

    // Assert
    assert_eq!(run.brief, [12]);

    Ok(())
}

#[test]
fn records_that_count_nothing_are_passed_over() -> TestResult {
    // Arrange
    let records = format!(
        "\n{}{}{{\"type\": \"assis",
        lines(&[
            json!({ "type": "mode", "mode": "plan" }),
            json!({ "type": "attachment", "message": "about \"usage\"", "usage": 1 }),
            json!({ "type": "attachment", "attachment": { "usage": { "totalTokens": 9 } } }),
        ]),
        lines(&[response("r1", 1, &json!([]))]),
    );

    // Act
    let run = read(records.as_bytes())?;

    // Assert
    assert_eq!(run.responses.len(), 1);

    Ok(())
}

#[test]
fn a_record_of_an_unknown_shape_makes_the_run_unreadable() {
    // Arrange
    let known = response("r1", 1, &json!([]));
    let changed = |path: &str, value: Value| {
        let mut record = known.clone();
        if let Some(field) = record.pointer_mut(path) {
            *field = value;
        }

        record
    };
    let counts = "line 2: an assistant record without the fields that count it";
    let mut split = usage(5);
    split["iterations"] = json!([usage(5), usage(5)]);
    let mut whole = usage(5);
    whole["iterations"] = json!([usage(5)]);

    // Act and assert
    assert!(run(&[known.clone(), changed("/message/usage", whole)]).is_ok());
    for (record, reason) in [
        (json!("secret"), "line 2: not a JSON record with a type"),
        (json!({}), "line 2: not a JSON record with a type"),
        (changed("/message/usage", json!({ "tokens": 5 })), counts),
        (changed("/message/usage/output_tokens", json!("5")), counts),
        (changed("/message/id", Value::Null), counts),
        (
            changed("/message/usage", split),
            "line 2: a response whose requests do not add up to its usage",
        ),
        (
            changed("/timestamp", json!("yesterday")),
            "line 2: a timestamp in an unknown form",
        ),
        (
            changed("/message/content", json!([{ "type": "tool_use" }])),
            "line 2: a tool call without an ID or a name",
        ),
        (
            changed("/type", json!("answer")),
            "line 2: a record of an unknown type that counts tokens",
        ),
        (
            json!({ "type": "answer", "usage": { "input_tokens": 10 } }),
            "line 2: a record of an unknown type that counts tokens",
        ),
        (
            json!({ "parts": [{ "usage": { "output_tokens": 5 } }], "type": "answer" }),
            "line 2: a record of an unknown type that counts tokens",
        ),
        (
            json!({ "message": { "content": 5 }, "timestamp": at(1), "type": "user" }),
            "line 2: a user record without the fields that read it",
        ),
        (
            json!({ "message": { "content": "" }, "timestamp": "", "type": "user" }),
            "line 2: a timestamp in an unknown form",
        ),
    ] {
        let read = run(&[known.clone(), record.clone()]).map(|run| run.responses.len());

        assert_eq!(
            read.map_err(|error| error.to_string()),
            Err(reason.to_owned()),
            "{record}"
        );
    }
}

#[test]
fn a_file_that_cannot_be_read_says_so() {
    // Act
    let read = read(BufReader::new(Broken)).map(|run| run.responses.len());

    // Assert
    assert_eq!(
        read.map_err(|error| error.to_string()),
        Err("cannot be read: broken disk".to_owned())
    );
}
