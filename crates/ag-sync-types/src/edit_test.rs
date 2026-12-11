use crate::edit::{Change, Current, Request};
use crate::human_input::{Forecast, Kind, Level, Set, When};
use crate::model::HumanInput;

#[test]
fn a_request_is_cleaned_and_kept_in_its_limits() {
    // Act
    let cleaned = Request::new(Some("  Draw\tthe roadmap \n"), Some("Goal\r\n"), None, None);
    let neither = Request::new(None, None, None, None);
    let empty = Request::new(Some(" "), None, None, None);
    let long_title = Request::new(Some(&"x".repeat(201)), None, None, None);
    let long_brief = Request::new(None, Some(&"x".repeat(4_001)), None, None);
    let longest = Request::new(Some(&"x".repeat(200)), Some(&"x".repeat(4_000)), None, None);

    // Assert
    assert_eq!(
        cleaned,
        Ok(Request {
            acceptance_criteria: None,
            brief: Some("Goal".to_owned()),
            human_input: None,
            keeps_required: false,
            title: Some("Draw the roadmap".to_owned()),
        })
    );
    assert_eq!(
        neither,
        Err(
            "title, brief, acceptance_criteria, or human_input must be given: name what to correct"
                .to_owned()
        )
    );
    let title = Err("title must be 1 to 200 characters".to_owned());
    assert_eq!(empty, title);
    assert_eq!(long_title, title);
    assert_eq!(
        long_brief,
        Err("brief must be at most 4000 characters".to_owned())
    );
    assert!(longest.is_ok());
}

#[test]
fn a_list_of_criteria_is_cleaned_and_refused_by_the_shared_rules() {
    // Arrange
    let list = vec!["  Tests\tpass \n".to_owned(), "Docs match".to_owned()];
    let repeated = vec!["Tests pass".to_owned(), "Tests pass".to_owned()];

    // Act
    let cleaned = Request::new(None, None, Some(&list), None);
    let wiped = Request::new(None, None, Some(&[]), None);
    let refused = Request::new(Some("Draw it"), None, Some(&repeated), None);

    // Assert
    assert_eq!(
        cleaned,
        Ok(Request {
            acceptance_criteria: Some(vec!["Tests pass".to_owned(), "Docs match".to_owned()]),
            brief: None,
            human_input: None,
            keeps_required: false,
            title: None,
        })
    );
    assert_eq!(
        wiped.map(|request| request.acceptance_criteria),
        Ok(Some(Vec::new()))
    );
    assert_eq!(
        refused,
        Err("acceptance_criteria: criterion 2 repeats criterion 1".to_owned())
    );
}

/// Decides a request of `title`, `brief`, and `criteria` against a task
/// titled `Old` with brief `Goal` and the criteria `One` and `Two`.
fn decided(
    (title, brief, criteria): (Option<&str>, Option<&str>, Option<&[&str]>),
    open: bool,
) -> Result<Option<Change>, String> {
    let list: Option<Vec<String>> =
        criteria.map(|list| list.iter().map(|one| (*one).to_owned()).collect());
    let current = vec!["One".to_owned(), "Two".to_owned()];
    let request = Request::new(title, brief, list.as_deref(), None)?;

    request.decide(
        9,
        Current {
            acceptance_criteria: &current,
            brief: "Goal",
            human_input: None,
            title: "Old",
        },
        open,
        5,
    )
}

#[test]
fn a_rename_works_in_any_state_and_a_brief_only_while_open() {
    // Act
    let renamed = decided((Some("Draw it"), None, None), false);
    let rewritten = decided((None, Some("New goal"), None), true);
    let both = decided((Some("Draw it"), Some("New goal"), None), true);
    let same = decided((Some("Old"), Some("Goal"), None), false);
    let closed = decided((Some("Draw it"), Some("New goal"), None), false);

    // Assert
    assert_eq!(
        renamed,
        Ok(Some(Change {
            acceptance_criteria: vec!["One".to_owned(), "Two".to_owned()],
            body: Some("title, was \"Old\"".to_owned()),
            brief: "Goal".to_owned(),
            human_input: None,
            title: "Draw it".to_owned(),
        }))
    );
    assert_eq!(
        rewritten.map(|change| change.map(|change| (change.body, change.brief, change.title))),
        Ok(Some((
            Some("brief".to_owned()),
            "New goal".to_owned(),
            "Old".to_owned()
        )))
    );
    assert_eq!(
        both.map(|change| change.map(|change| change.body)),
        Ok(Some(Some("title and brief, title was \"Old\"".to_owned())))
    );
    assert_eq!(same, Ok(None));
    assert_eq!(
        closed,
        Err(
            "brief can change only while a task is open, and #9 is closed: correct only its \
             title, or file a follow-up with follows_up=9"
                .to_owned()
        )
    );
}

#[test]
fn every_mix_of_changed_parts_has_its_own_body() {
    // Arrange
    let criteria: Option<&[&str]> = Some(&["Three"]);
    let body = |title, brief, criteria| {
        decided((title, brief, criteria), true).map(|change| change.map(|change| change.body))
    };

    // Act
    let only = body(None, None, criteria);
    let with_title = body(Some("Draw it"), None, criteria);
    let with_brief = body(None, Some("New goal"), criteria);
    let all = body(Some("Draw it"), Some("New goal"), criteria);

    // Assert
    assert_eq!(only, Ok(Some(Some("acceptance criteria".to_owned()))));
    assert_eq!(
        with_title,
        Ok(Some(Some(
            "title and acceptance criteria, title was \"Old\"".to_owned()
        )))
    );
    assert_eq!(
        with_brief,
        Ok(Some(Some("brief and acceptance criteria".to_owned())))
    );
    assert_eq!(
        all,
        Ok(Some(Some(
            "title, brief, and acceptance criteria, title was \"Old\"".to_owned()
        )))
    );
}

#[test]
fn criteria_change_whole_only_while_open_and_naming_what_it_has_changes_nothing() {
    // Arrange
    let replaced: Option<&[&str]> = Some(&["Three"]);
    let cleared: Option<&[&str]> = Some(&[]);
    let same: Option<&[&str]> = Some(&["One", "Two"]);

    // Act
    let replace = decided((None, None, replaced), true);
    let clear = decided((None, None, cleared), true);
    let unchanged = decided((None, None, same), true);
    let unchanged_closed = decided((Some("Old"), None, same), false);
    let closed = decided((None, None, replaced), false);
    let closed_with_brief = decided((None, Some("New goal"), replaced), false);

    // Assert
    assert_eq!(
        replace.map(|change| change.map(|change| change.acceptance_criteria)),
        Ok(Some(vec!["Three".to_owned()]))
    );
    assert_eq!(
        clear.map(|change| change.map(|change| change.acceptance_criteria)),
        Ok(Some(Vec::new()))
    );
    assert_eq!(unchanged, Ok(None));
    assert_eq!(unchanged_closed, Ok(None));
    assert_eq!(
        closed,
        Err(
            "acceptance_criteria can change only while a task is open, and #9 is closed: correct \
             only its title, or file a follow-up with follows_up=9"
                .to_owned()
        )
    );
    assert_eq!(
        closed_with_brief,
        Err(
            "brief and acceptance_criteria can change only while a task is open, and #9 is \
             closed: correct only its title, or file a follow-up with follows_up=9"
                .to_owned()
        )
    );
}

fn forecast(level: Level) -> Forecast {
    Forecast {
        topic: None,
        kind: Some(Kind::Decision),
        level,
        what: Some("pick the model".to_owned()),
        when: Some(When::BeforeStart),
    }
}

fn stored(level: Level, set_at_ms: u64) -> HumanInput {
    forecast(level).at(set_at_ms)
}

/// Decides setting `new` on an open or closed task titled `Old` whose
/// forecast is `current`, at 5.
fn decided_forecast(
    new: Forecast,
    current: Option<&HumanInput>,
    open: bool,
) -> Result<Option<Change>, String> {
    let list = vec!["One".to_owned()];

    Request::new(None, None, None, Some(new))?.decide(
        9,
        Current {
            acceptance_criteria: &list,
            brief: "Goal",
            human_input: current,
            title: "Old",
        },
        open,
        5,
    )
}

#[test]
fn a_forecast_alone_sets_without_a_task_edited_and_is_checked_first() {
    // Arrange
    let refused = Forecast {
        what: None,
        ..forecast(Level::Likely)
    };

    // Act
    let set = decided_forecast(forecast(Level::Required), None, true);
    let request = Request::new(None, None, None, Some(refused));

    // Assert
    assert_eq!(
        set,
        Ok(Some(Change {
            acceptance_criteria: vec!["One".to_owned()],
            body: None,
            brief: "Goal".to_owned(),
            human_input: Some(Set {
                body: "required, decision, before start: pick the model".to_owned(),
                forecast: stored(Level::Required, 5),
            }),
            title: "Old".to_owned(),
        }))
    );
    assert_eq!(
        request,
        Err("human_input with level likely needs kind, when, and what".to_owned())
    );
}

#[test]
fn a_forecast_beside_a_text_change_keeps_both_and_naming_the_forecast_changes_nothing() {
    // Arrange
    let current = stored(Level::Likely, 2);
    let list = vec!["One".to_owned()];
    let request = Request::new(Some("New"), None, None, Some(forecast(Level::Certain)));

    // Act
    let both = request.and_then(|request| {
        request.decide(
            9,
            Current {
                acceptance_criteria: &list,
                brief: "Goal",
                human_input: Some(&current),
                title: "Old",
            },
            true,
            5,
        )
    });
    let same = decided_forecast(forecast(Level::Likely), Some(&current), true);

    // Assert
    assert_eq!(
        both.map(|change| change.map(|change| (change.body, change.human_input))),
        Ok(Some((
            Some("title, was \"Old\"".to_owned()),
            Some(Set {
                body: "certain, decision, before start: pick the model, was likely".to_owned(),
                forecast: stored(Level::Certain, 5),
            })
        )))
    );
    assert_eq!(same, Ok(None));
}

#[test]
fn a_forecast_of_a_closed_task_is_refused_naming_it() {
    // Act
    let closed = decided_forecast(forecast(Level::Likely), None, false);
    let unchanged = decided_forecast(
        forecast(Level::Likely),
        Some(&stored(Level::Likely, 1)),
        false,
    );

    // Assert
    assert_eq!(
        closed,
        Err(
            "human_input can change only while a task is open, and #9 is closed: correct only its \
             title, or file a follow-up with follows_up=9"
                .to_owned()
        )
    );
    assert_eq!(unchanged, Ok(None));
}

/// Decides, for an agent, setting `new` on a task whose forecast is
/// `current`, at 5.
fn decided_for_agent(
    new: Forecast,
    current: &HumanInput,
    open: bool,
) -> Result<Option<Change>, String> {
    let list = vec!["One".to_owned()];

    Request::new(None, None, None, Some(new))?
        .keeping_required()
        .decide(
            9,
            Current {
                acceptance_criteria: &list,
                brief: "Goal",
                human_input: Some(current),
                title: "Old",
            },
            open,
            5,
        )
}

#[test]
fn an_agent_never_changes_or_clears_a_required_forecast() {
    // Arrange
    let required = stored(Level::Required, 1);

    // Act
    let changed = decided_for_agent(forecast(Level::Certain), &required, true);
    let cleared = decided_for_agent(Forecast::none(), &required, true);
    let same = decided_for_agent(forecast(Level::Required), &required, true);
    let closed = decided_for_agent(forecast(Level::Certain), &required, false);
    let raised = decided_for_agent(forecast(Level::Required), &stored(Level::Likely, 1), true);
    let lowered = decided_for_agent(forecast(Level::Likely), &stored(Level::Certain, 1), true);

    // Assert
    let refusal = Err(
        "human_input of #9 has level required, so it cannot be changed or cleared with edit_task: \
         the user answers it with record_input or on the task's page"
            .to_owned(),
    );
    assert_eq!(changed, refusal);
    assert_eq!(cleared, refusal);
    assert_eq!(same, Ok(None), "naming the forecast it has changes nothing");
    assert!(
        closed
            .as_ref()
            .err()
            .is_some_and(|text| text.contains("can change only while a task is open")),
        "a closed task's refusal comes first"
    );
    assert!(
        matches!(raised, Ok(Some(_))),
        "any level may be raised to required"
    );
    assert!(matches!(lowered, Ok(Some(_))), "other levels change freely");
}

#[test]
fn a_request_that_does_not_keep_a_required_forecast_changes_it() {
    // Act
    let cleared = decided_forecast(Forecast::none(), Some(&stored(Level::Required, 1)), true);

    // Assert
    assert!(matches!(cleared, Ok(Some(_))));
}

#[test]
fn an_agent_naming_the_required_forecast_of_a_closed_task_changes_nothing() {
    // Act
    let same = decided_for_agent(
        forecast(Level::Required),
        &stored(Level::Required, 1),
        false,
    );

    // Assert
    assert_eq!(same, Ok(None));
}
