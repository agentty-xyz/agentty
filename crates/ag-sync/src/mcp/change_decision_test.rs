//! A person's change of what an agent decided, over the tools: how it is
//! recorded, how every reader sees it, and what it does to the work.

use serde_json::{Value, json};

use super::{Fixture, McpCaller, TestResult, claim_id_of};
use crate::service::test_support::{OWNER, PROJECT_KEY, STRANGER, access};

/// The arguments that decide the eviction policy with `claim_id`, which settle
/// the forecast unless `question` names one of the agent's own.
fn deciding(claim_id: &str, question: Option<&str>) -> Value {
    json!({
        "number": 1, "claim_id": claim_id, "settles_forecast": question.is_none(),
        "question": question, "options": ["LRU", "FIFO"], "choice": "LRU",
        "reason": "Queries repeat.", "undo": "Change the constant.",
    })
}

/// Returns the `seq` that `text`, the answer of `record_decision` or
/// `record_input`, says it recorded.
fn seq_of(text: &str) -> TestResult<u64> {
    let digits: String = text
        .split_once("as seq ")
        .map_or_default(|(_, rest)| rest.chars().take_while(char::is_ascii_digit).collect());

    digits
        .parse()
        .map_err(|_| format!("no seq in: {text}").into())
}

impl Fixture {
    /// Files task 1, which asks for an eviction policy, holds it, and settles
    /// its question as the agent. Returns its `claim_id` and the decision's
    /// `seq`.
    async fn decided(&self) -> TestResult<(String, u64)> {
        let created = self
            .ok(
                "create_task",
                json!({
                    "acceptance_criteria": ["It works"], "title": "Cache results",
                    "brief": "Goal", "milestone": 1, "claim": true, "session": "cache",
                    "human_input": {
                        "level": "likely", "kind": "decision", "when": "at_landing",
                        "what": "Which eviction policy?"
                    },
                }),
            )
            .await?;
        let claim_id = claim_id_of(&created)?;
        let recorded = self
            .ok("record_decision", deciding(&claim_id, None))
            .await?;

        Ok((claim_id, seq_of(&recorded)?))
    }

    /// Calls `tool` as `caller` and returns the text of its refusal.
    async fn refused_for(
        &self,
        caller: &McpCaller,
        tool: &str,
        arguments: Value,
    ) -> TestResult<String> {
        match self.call(caller, tool, arguments).await? {
            (true, text) => Ok(text),
            (false, text) => Err(format!("{tool} was not refused: {text}").into()),
        }
    }
}

#[tokio::test]
async fn a_change_on_an_open_task_is_shown_first_and_the_finish_waits_until_the_work_follows()
-> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let (claim_id, decided) = fixture.decided().await?;
    let finish = json!({
        "number": 1, "claim_id": claim_id, "criteria_met": [1], "summary": "Cached",
    });
    let mut following = finish.clone();
    following["work_follows_change"] = json!(true);

    // Act
    let recorded = fixture
        .ok(
            "record_input",
            json!({
                "number": 1, "decision": decided, "text": "FIFO, it is simpler",
                "session": "planning",
            }),
        )
        .await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let changes = fixture.ok("list_changes", json!({})).await?;
    let context = fixture.ok("project_context", json!({})).await?;
    let refused = fixture
        .refused_for(&fixture.octocat, "finish_task", finish)
        .await?;
    fixture
        .ok(
            "release_task",
            json!({ "number": 1, "claim_id": claim_id, "note": "Half done." }),
        )
        .await?;
    let claimed = fixture.ok("claim_task", json!({ "number": 1 })).await?;
    following["claim_id"] = json!(claim_id_of(&claimed)?);
    let finished = fixture.ok("finish_task", following).await?;
    let done = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let answered = seq_of(&recorded)?;

    // Assert
    assert_eq!(
        recorded,
        format!(
            "Recorded as seq {answered} by session \"planning\" as the words of octocat: this \
             answer to \"Which eviction policy?\" on #1 replaces decision {decided}, and every \
             reader sees it first. The work of #1 must follow it: finish_task refuses #1 until \
             its session passes work_follows_change=true. If you hold it, change the work now; if \
             another session does, it reads the answer in get_task."
        )
    );
    let replaced = format!(
        "That answer is seq {answered}. It replaced the choice of the agent in session \"cache\" \
         (account octocat) on 2026-11-24, which no longer holds:\n    Question: Which eviction \
         policy?\n    Choice: LRU\n    Reason: Queries repeat.\n    Undo: Change the constant.\n"
    );
    let block = format!(
        "Human input: likely decision at landing: Which eviction policy?\nRecorded by session \
         \"planning\" as the words of octocat at 2026-11-24T10:00:00Z; follow it:\n    FIFO, it \
         is simpler\n{replaced}Make the work follow each change before you finish the task: \
         finish_task takes it only with work_follows_change=true.\n"
    );
    assert!(read.contains(&block), "{read}");
    assert!(claimed.contains(&block), "{claimed}");
    assert!(!read.contains("Decided by the agent"), "{read}");
    assert!(
        changes.contains(
            "human_input_recorded by octocat in session \"planning\"\n    FIFO, it is simpler\n"
        ),
        "{changes}"
    );
    assert!(!context.contains("Decided by agents"), "{context}");
    assert!(
        refused.starts_with(
            "#1 is not finished, and its claim stays held, since a person changed what an agent \
             decided on it.\nA person changed what an agent decided on \"Which eviction \
             policy?\", recorded by session \"planning\" as the words of octocat at \
             2026-11-24T10:00:00Z; follow it:\n    FIFO, it is simpler\n"
        ) && refused.contains(&replaced)
            && refused.contains("call finish_task again with work_follows_change=true"),
        "{refused}"
    );
    assert!(
        finished.starts_with("Finished #1")
            && finished.contains(
                "\nYou confirmed that the work follows what a person changed:\n- Which eviction \
                 policy?: FIFO, it is simpler\nIf the work does not follow one of them, file a \
                 follow-up of the task now."
            ),
        "{finished}"
    );
    assert!(
        done.contains(&replaced) && !done.contains("Make the work follow"),
        "{done}"
    );

    Ok(())
}

#[tokio::test]
async fn a_change_on_a_done_task_names_the_follow_up_sync_filed() -> TestResult {
    // Arrange: a decision of the agent's own beside the one that settles the
    // forecast.
    let fixture = Fixture::new().await?;
    let (claim_id, _) = fixture.decided().await?;
    let beside = seq_of(
        &fixture
            .ok("record_decision", deciding(&claim_id, Some("Which port?")))
            .await?,
    )?;
    fixture
        .ok(
            "finish_task",
            json!({
                "number": 1, "claim_id": claim_id, "criteria_met": [1], "summary": "Cached",
            }),
        )
        .await?;
    let change =
        |decision: u64, text: &str| json!({ "number": 1, "decision": decision, "text": text });

    // Act
    let first = fixture
        .ok("record_input", change(beside, "Port 80"))
        .await?;
    let answered = seq_of(&first)?;
    let second = fixture
        .ok("record_input", change(answered, "Port 81"))
        .await?;
    let twice = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let third = fixture
        .ok("record_input", change(seq_of(&second)?, "Port 82"))
        .await?;
    let repeated = fixture
        .refused_for(&fixture.octocat, "record_input", change(beside, "Port 80"))
        .await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let filed = fixture.ok("get_task", json!({ "number": 4 })).await?;
    let context = fixture.ok("project_context", json!({})).await?;

    // Assert
    assert!(
        first.starts_with(&format!(
            "Recorded as seq {answered} by a session that gave no label as the words of octocat: \
             this answer to \"Which port?\""
        )) && first.ends_with(
            "#1 is done, so Sync filed #2 in M1 to make its work follow the answer, and reopened \
             that milestone: do not file another."
        ),
        "{first}"
    );
    assert!(
        second.ends_with(
            "so Sync filed #3 in M1 to make its work follow the answer: do not file another."
        ),
        "{second}"
    );
    assert!(
        twice.contains("which no longer holds:\n    Port 80\n")
            && !twice.contains("Answers before that one"),
        "{twice}"
    );
    assert!(third.contains("Sync filed #4"), "{third}");
    assert!(repeated.contains("no longer stands"), "{repeated}");
    assert!(
        read.contains("Decided by the agent in session \"cache\"")
            && read.contains(
                "A person changed what an agent decided on \"Which port?\", recorded by a session \
                 that gave no label as the words of octocat at "
            ),
        "{read}"
    );
    assert!(
        read.contains(
            ", which no longer holds:\n    Question: Which port?\n    Choice: LRU\n    Reason: \
             Queries repeat.\n    Undo: Change the constant.\nIt also replaced an earlier answer, \
             recorded by a session that gave no label as the words of octocat at \
             2026-11-24T10:00:00Z, which no longer holds:\n    Port 81\nAnswers before that one, \
             which the task's events hold: 1.\n"
        ),
        "the agent's choice stays readable: {read}"
    );
    assert!(
        filed.contains("Follows up: #1")
            && filed
                .contains("**New answer, recorded by a session that gave no label as the words")
            && filed.contains("**Old choice, the agent's:** LRU")
            && filed.contains("Sync filed #2, #3 for an earlier answer"),
        "{filed}"
    );
    assert!(
        !context.contains("Fix first"),
        "the follow-up is no repair: {context}"
    );

    Ok(())
}

#[tokio::test]
async fn an_answer_recorded_without_a_label_reads_as_no_page_and_no_person_took_it() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let (_, _) = fixture.decided().await?;

    // Act
    let recorded = fixture
        .ok(
            "record_input",
            json!({ "number": 1, "text": "FIFO", "session": " " }),
        )
        .await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;

    // Assert
    assert!(
        recorded.contains("by a session that gave no label as the words of octocat"),
        "{recorded}"
    );
    assert!(
        read.contains(
            "Recorded by a session that gave no label as the words of octocat at \
             2026-11-24T10:00:00Z; follow it:\n    FIFO\n"
        ) && !read.contains("Answered by"),
        "{read}"
    );

    Ok(())
}

#[tokio::test]
async fn only_the_owner_and_the_creator_change_a_decision_and_a_canceled_task_gets_no_follow_up()
-> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.admit_hubot().await?;
    let hubot = McpCaller {
        project: Some(
            access(STRANGER, OWNER, PROJECT_KEY).map_err(|refusal| format!("{refusal:?}"))?,
        ),
        ..fixture.hubot.clone()
    };
    let (_, decided) = fixture.decided().await?;
    let change = json!({ "number": 1, "decision": decided, "text": "FIFO" });

    // Act
    let member = fixture
        .refused_for(&hubot, "record_input", change.clone())
        .await?;
    let labeled = fixture
        .refused_for(
            &fixture.octocat,
            "record_input",
            json!({ "number": 1, "text": "FIFO", "session": "changed decision" }),
        )
        .await?;
    fixture
        .ok(
            "cancel_task",
            json!({ "number": 1, "reason": "Not needed" }),
        )
        .await?;
    let canceled = fixture.ok("record_input", change).await?;

    // Assert
    assert!(
        member.starts_with(
            "Only the project's owner or the creator of #1 changes what an agent decided on it, \
             and your account is neither. Nothing was recorded."
        ),
        "{member}"
    );
    assert!(
        labeled.contains("session must not be `changed decision`"),
        "{labeled}"
    );
    assert!(
        canceled.ends_with("#1 is canceled, so there is no work to change."),
        "{canceled}"
    );

    Ok(())
}
