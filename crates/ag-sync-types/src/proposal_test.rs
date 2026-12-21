use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::checkpoint::OpenGraph;
use crate::dependency::{Edge, Status};
use crate::human_input::{Forecast, Kind, Level, When};
use crate::limit::{
    BRIEF_MAX_CHARS, CREATE_TASKS_MAX, MILESTONE_GOAL_MAX_CHARS, MILESTONE_TITLE_MAX_CHARS,
    PLANNING_HORIZON, PROPOSAL_QUESTION_MAX_CHARS, PROPOSAL_QUESTIONS_MAX, TITLE_MAX_CHARS,
};
use crate::model::{MilestoneStatus, TaskKind, TaskLink};
use crate::proposal::{NewMilestone, Proposal, ProposedMilestone, ProposedTask, Snapshot};

/// A project whose tasks 1 to 20 are open but #3 done and #4 canceled, with
/// #12 to #20 each waiting on the one before, so #20 is eight deep;
/// milestones M1 open, M2 done, M3 canceled; two repositories. The
/// proposal's first task is #21.
fn project() -> Snapshot {
    let mut tasks: BTreeMap<u64, Status> = (1..=20).map(|task| (task, Status::Open)).collect();
    tasks.insert(3, Status::Done);
    tasks.insert(4, Status::Canceled);
    let open: BTreeSet<u64> = (1..=20).filter(|task| ![3, 4].contains(task)).collect();

    Snapshot {
        graph: OpenGraph {
            edges: (13..=20)
                .map(|task| Edge {
                    depends_on: task - 1,
                    task,
                })
                .collect(),
            tasks: open,
        },
        milestones: BTreeMap::from([
            (1, MilestoneStatus::Open),
            (2, MilestoneStatus::Done),
            (3, MilestoneStatus::Canceled),
        ]),
        next_milestone: 4,
        next_task: 21,
        repositories: vec!["acme/app".to_owned(), "acme/docs".to_owned()],
        tasks,
    }
}

fn forecast() -> Forecast {
    Forecast {
        kind: Some(Kind::Decision),
        level: Level::Likely,
        topic: None,
        what: Some("pick the index".to_owned()),
        when: Some(When::MidWork),
    }
}

fn task(title: &str) -> ProposedTask {
    ProposedTask {
        acceptance_criteria: vec!["Search answers".to_owned()],
        brief: "Add the search.".to_owned(),
        depends_on: Vec::new(),
        depends_on_new: Vec::new(),
        human_input: Some(Forecast::none()),
        kind: TaskKind::Task,
        links: Vec::new(),
        repository: Some("acme/app".to_owned()),
        title: title.to_owned(),
    }
}

fn proposal(tasks: Vec<ProposedTask>) -> Proposal {
    Proposal {
        milestone: ProposedMilestone::Existing(1),
        questions: Vec::new(),
        tasks,
    }
}

fn new_milestone() -> NewMilestone {
    NewMilestone {
        acceptance_criteria: vec!["Search ships".to_owned()],
        depends_on: vec![1],
        goal: "Find tasks.".to_owned(),
        title: "Search".to_owned(),
    }
}

/// Returns the refusal of `proposal` in the project.
fn refusal(proposal: &Proposal) -> String {
    proposal.check(&project()).err().unwrap_or_default()
}

/// Returns the refusal of a proposal of two tasks whose second is changed
/// by `change`.
fn at_second(change: fn(&mut ProposedTask)) -> String {
    let mut second = task("Add the query");
    change(&mut second);

    refusal(&proposal(vec![task("Add the index"), second]))
}

#[test]
fn a_valid_proposal_for_an_existing_milestone_is_allowed() {
    // Arrange
    let mut first = task("Add the index");
    first.depends_on = vec![1, 3];
    first.human_input = Some(forecast());
    first.links = vec![TaskLink {
        label: Some("related".to_owned()),
        target: "#7".to_owned(),
    }];
    let mut second = task("Add the query");
    second.depends_on_new = vec![1];
    second.repository = Some("ACME/docs".to_owned());
    let mut third = task("Plan the ranking");
    third.kind = TaskKind::Checkpoint;
    third.acceptance_criteria = Vec::new();
    third.human_input = None;
    third.depends_on = vec![2];
    third.depends_on_new = vec![2];
    let mut proposal = proposal(vec![first, second, third]);
    proposal.questions = vec!["Index titles only?".to_owned()];

    // Act
    let checked = proposal.check(&project());

    // Assert
    assert_eq!(checked, Ok(()));
}

#[test]
fn a_valid_proposal_for_a_new_milestone_is_allowed() {
    // Arrange
    let mut proposal = proposal(vec![task("Add the index")]);
    proposal.milestone = ProposedMilestone::New(NewMilestone {
        depends_on: vec![1, 2],
        ..new_milestone()
    });
    let mut bare = proposal.clone();
    bare.milestone = ProposedMilestone::New(NewMilestone {
        acceptance_criteria: Vec::new(),
        depends_on: Vec::new(),
        goal: String::new(),
        title: "Search".to_owned(),
    });

    // Act
    let checked = proposal.check(&project());
    let bare_checked = bare.check(&project());

    // Assert
    assert_eq!(checked, Ok(()));
    assert_eq!(bare_checked, Ok(()));
}

#[test]
fn questions_are_few_and_one_line_each() {
    // Arrange
    let mut many = proposal(vec![task("Add the index")]);
    many.questions = vec!["Why?".to_owned(); PROPOSAL_QUESTIONS_MAX + 1];
    let mut empty = many.clone();
    empty.questions = vec![" \n ".to_owned()];
    let mut long = many.clone();
    long.questions = vec!["?".repeat(PROPOSAL_QUESTION_MAX_CHARS + 1)];
    let mut exact = many.clone();
    exact.questions = vec!["?".repeat(PROPOSAL_QUESTION_MAX_CHARS); PROPOSAL_QUESTIONS_MAX];

    // Act
    let refused = [refusal(&many), refusal(&empty), refusal(&long)];
    let allowed = exact.check(&project());

    // Assert
    assert_eq!(
        refused,
        [
            format!("questions must hold at most {PROPOSAL_QUESTIONS_MAX} questions"),
            format!("questions must be 1 to {PROPOSAL_QUESTION_MAX_CHARS} characters"),
            format!("questions must be 1 to {PROPOSAL_QUESTION_MAX_CHARS} characters"),
        ]
    );
    assert_eq!(allowed, Ok(()));
}

#[test]
fn an_existing_milestone_must_be_open() {
    // Arrange
    let mut done = proposal(vec![task("Add the index")]);
    done.milestone = ProposedMilestone::Existing(2);
    let mut none = done.clone();
    none.milestone = ProposedMilestone::Existing(9);

    // Act
    let refused = [refusal(&done), refusal(&none)];

    // Assert
    assert_eq!(
        refused,
        [
            "milestone must be the number of an open milestone of this project; M2 is done",
            "milestone must be the number of an open milestone of this project; there is no M9",
        ]
    );
}

#[test]
fn a_new_milestone_follows_the_milestone_rules() {
    // Arrange
    let with = |change: fn(&mut NewMilestone)| {
        let mut milestone = new_milestone();
        change(&mut milestone);
        let mut proposal = proposal(vec![task("Add the index")]);
        proposal.milestone = ProposedMilestone::New(milestone);

        refusal(&proposal)
    };

    // Act
    let empty_title = with(|milestone| milestone.title = " ".to_owned());
    let long_title = with(|milestone| {
        milestone.title = "t".repeat(MILESTONE_TITLE_MAX_CHARS + 1);
    });
    let long_goal = with(|milestone| {
        milestone.goal = "g".repeat(MILESTONE_GOAL_MAX_CHARS + 1);
    });
    let repeated = with(|milestone| {
        milestone.acceptance_criteria = vec!["Done".to_owned(), "Done".to_owned()];
    });
    let unknown = with(|milestone| milestone.depends_on = vec![9]);
    let canceled = with(|milestone| milestone.depends_on = vec![3]);

    // Assert
    assert_eq!(empty_title, "milestone: title must be 1 to 200 characters");
    assert_eq!(long_title, "milestone: title must be 1 to 200 characters");
    assert_eq!(long_goal, "milestone: goal must be at most 4000 characters");
    assert_eq!(
        repeated,
        "milestone: acceptance_criteria: criterion 2 repeats criterion 1"
    );
    assert_eq!(
        unknown,
        "milestone: depends_on names M9, which is no milestone of the project"
    );
    assert_eq!(
        canceled,
        "milestone: depends_on names M3, which is canceled: depend on the milestone that replaces \
         it"
    );
}

#[test]
fn a_proposal_holds_one_to_the_most_tasks_of_a_call() {
    // Arrange
    let none = proposal(Vec::new());
    let many = proposal(vec![task("Add the index"); CREATE_TASKS_MAX + 1]);

    // Act
    let refused = [refusal(&none), refusal(&many)];

    // Assert
    let message =
        format!("tasks must name 1 to {CREATE_TASKS_MAX} tasks; propose a checkpoint for the rest");
    assert_eq!(refused, [message.clone(), message]);
}

#[test]
fn a_task_follows_the_task_rules_and_names_its_position() {
    // Act
    let empty_title = at_second(|task| task.title = String::new());
    let long_title = at_second(|task| task.title = "t".repeat(TITLE_MAX_CHARS + 1));
    let long_brief = at_second(|task| task.brief = "b".repeat(BRIEF_MAX_CHARS + 1));
    let no_criteria = at_second(|task| task.acceptance_criteria = Vec::new());
    let blank_criterion = at_second(|task| task.acceptance_criteria = vec![" ".to_owned()]);
    let no_forecast = at_second(|task| task.human_input = None);
    let late_required = at_second(|task| {
        task.human_input = Some(Forecast {
            level: Level::Required,
            ..forecast()
        });
    });
    let too_many_links = at_second(|task| {
        task.links = (1..=6)
            .map(|number| TaskLink {
                label: None,
                target: format!("#{number}"),
            })
            .collect();
    });
    let no_repository = at_second(|task| task.repository = None);
    let other_repository = at_second(|task| task.repository = Some("someone/else".to_owned()));

    // Assert
    assert_eq!(empty_title, "@2: title must be 1 to 200 characters");
    assert_eq!(long_title, "@2: title must be 1 to 200 characters");
    assert_eq!(long_brief, "@2: brief must be at most 4000 characters");
    assert_eq!(
        no_criteria,
        "@2: acceptance_criteria must list 1 to 10 criteria for a task or bug: what must be true \
         for it to count as done"
    );
    assert_eq!(
        blank_criterion,
        "@2: acceptance_criteria: criterion 1 must be 1 to 200 characters"
    );
    assert_eq!(
        no_forecast,
        "@2: human_input must be set for a task or bug: { \"level\": \"none\" } when no person's \
         input is needed"
    );
    assert_eq!(
        late_required,
        "@2: human_input level required is due before_start or at_landing, not mid_work: forecast \
         it as certain, or file it as a task of its own"
    );
    assert_eq!(too_many_links, "@2: add must name at most 5 links");
    assert!(no_repository.starts_with("@2: repository is required"));
    assert!(other_repository.starts_with("@2: repository someone/else is not one of"));
}

#[test]
fn dependencies_follow_the_call_rules_and_name_the_position() {
    // Act
    let unknown = at_second(|task| task.depends_on = vec![99]);
    let canceled = at_second(|task| task.depends_on = vec![4]);
    let itself = at_second(|task| task.depends_on = vec![22]);
    let later = at_second(|task| task.depends_on_new = vec![2]);

    // Assert
    assert_eq!(
        unknown,
        "@2: depends_on names #99, which is no task of the project"
    );
    assert_eq!(
        canceled,
        "@2: depends_on names #4, which is canceled: depend on the task that replaces it"
    );
    assert_eq!(itself, "@2: depends_on names #22, the task itself");
    assert_eq!(
        later,
        "@2: depends_on_new names @2, which is no earlier task of this call"
    );
}

#[test]
fn a_task_past_the_planning_horizon_must_be_a_checkpoint() {
    // Arrange: #20 is eight deep from #12, so #21 on it is nine deep and the
    // tasks that wait on each other after it are ten, eleven, and twelve.
    let mut first = task("Add the index");
    first.depends_on = vec![20];
    let chained = |position: u64| {
        let mut task = task("Add the query");
        task.title = format!("Step {position}");
        task.depends_on_new = vec![position - 1];
        task
    };
    let mut checkpoint = chained(3);
    checkpoint.kind = TaskKind::Checkpoint;

    // Act
    let within = proposal(vec![first.clone(), chained(2)]).check(&project());
    let past = refusal(&proposal(vec![first.clone(), chained(2), chained(3)]));
    let held = proposal(vec![first, chained(2), checkpoint]).check(&project());

    // Assert
    assert_eq!(PLANNING_HORIZON, 10);
    assert_eq!(within, Ok(()));
    assert_eq!(held, Ok(()));
    assert_eq!(
        past,
        "@3: depends_on would put #23 after a chain of 11 open tasks from #12, past the planning \
         horizon of 10: make #23 a checkpoint with kind=checkpoint, or plan only up to a \
         checkpoint and leave the rest to it"
    );
}

#[test]
fn a_proposal_keeps_its_shape_on_the_wire() {
    // Arrange
    let mut proposal = proposal(vec![task("Add the index")]);
    proposal.milestone = ProposedMilestone::New(new_milestone());
    let wire = json!({
        "milestone": { "new": {
            "acceptance_criteria": ["Search ships"],
            "depends_on": [1],
            "goal": "Find tasks.",
            "title": "Search",
        } },
        "tasks": [{
            "acceptance_criteria": ["Search answers"],
            "brief": "Add the search.",
            "human_input": { "level": "none" },
            "repository": "acme/app",
            "title": "Add the index",
        }],
    });

    // Act
    let serialized = serde_json::to_value(&proposal).unwrap_or_default();
    let parsed: Result<Proposal, _> = serde_json::from_value(wire.clone());

    // Assert
    assert_eq!(serialized, wire);
    assert_eq!(parsed.ok(), Some(proposal));
}

#[test]
fn a_proposal_never_files_a_spike() {
    // Arrange
    let mut spike = task("Try the index");
    spike.kind = TaskKind::Spike;

    // Act
    let answer = refusal(&proposal(vec![spike]));

    // Assert
    assert_eq!(
        answer,
        "@1: kind must be task, bug, or checkpoint: a proposal never files a spike"
    );
}
