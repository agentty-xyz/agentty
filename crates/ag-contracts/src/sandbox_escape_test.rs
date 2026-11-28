use super::{SandboxEscapeRequest, SandboxEscapeScope, SandboxEscapes};

#[test]
fn test_question_shows_the_command_and_reason_with_three_answers() {
    // Arrange
    let request = SandboxEscapeRequest::new(
        "prek run e2e-container --all-files --hook-stage manual",
        "recording GIFs needs the Podman machine",
    )
    .expect("displayable command");

    // Act
    let question = request.question();

    // Assert
    assert_eq!(
        question.text,
        "Run outside the sandbox?\nprek run e2e-container --all-files --hook-stage \
         manual\nReason: recording GIFs needs the Podman machine"
    );
    assert_eq!(
        question.options,
        [
            "Run it outside the sandbox",
            "Always run this command outside the sandbox in this session",
            "Keep it in the sandbox",
        ]
    );
}

#[test]
fn test_new_folds_the_reason_onto_one_line() {
    // Arrange, Act
    let request = SandboxEscapeRequest::new("podman ps", "  needs\nthe\t\u{7}machine  ")
        .expect("displayable command");

    // Assert
    assert_eq!(request.reason, "needs the machine");
}

#[test]
fn test_new_shortens_a_long_reason_within_the_limit() {
    // Arrange
    let reason = "x".repeat(400);

    // Act
    let request = SandboxEscapeRequest::new("podman ps", &reason).expect("displayable command");

    // Assert
    assert_eq!(request.reason.chars().count(), 300);
    assert!(request.reason.ends_with('…'));
}

#[test]
fn test_new_refuses_commands_that_cannot_be_shown_exactly() {
    // Arrange, Act, Assert
    for command in [
        "",
        "  \n ",
        "echo\tx",
        "echo caf\u{e9}",
        "echo \u{202e}x",
        "a\rb",
    ] {
        assert_eq!(
            SandboxEscapeRequest::new(command, "why"),
            None,
            "{command:?}"
        );
    }
}

#[test]
fn test_from_question_round_trips_multi_line_commands_and_long_reasons() {
    // Arrange
    let requests = [
        SandboxEscapeRequest::new("cd sub &&\nmake\nReason: fake", "real reason"),
        SandboxEscapeRequest::new("podman ps", &"why ".repeat(200)),
    ];

    for request in requests {
        let request = request.expect("displayable command");

        // Act
        let parsed = SandboxEscapeRequest::from_question(&request.question().text);

        // Assert
        assert_eq!(parsed, Some(request));
    }
}

#[test]
fn test_from_question_ignores_other_questions() {
    // Arrange, Act, Assert
    for text in [
        "Which database?",
        "Run outside the sandbox?",
        "Run outside the sandbox?\npodman ps",
        "Run outside the sandbox? podman ps\nReason: why",
        "Run outside the sandbox?\npodman ps\nReason:  two  spaces",
        "Run outside the sandbox?\ncaf\u{e9}\nReason: why",
    ] {
        assert_eq!(SandboxEscapeRequest::from_question(text), None, "{text:?}");
    }
}

#[test]
fn test_from_answer_maps_the_approving_answers_only() {
    // Arrange
    let options = SandboxEscapeRequest::new("podman ps", "why")
        .expect("displayable command")
        .question()
        .options;

    // Act
    let scopes = options
        .iter()
        .map(|answer| SandboxEscapeScope::from_answer(answer))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        scopes,
        [
            Some(SandboxEscapeScope::NextTurn),
            Some(SandboxEscapeScope::Session),
            None
        ]
    );
    assert_eq!(SandboxEscapeScope::from_answer("yes"), None);
}

#[test]
fn test_sandbox_escapes_default_to_unavailable() {
    // Arrange, Act, Assert
    assert_eq!(SandboxEscapes::default(), SandboxEscapes::Unavailable);
}
