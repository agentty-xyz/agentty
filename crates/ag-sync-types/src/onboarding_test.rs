use crate::acceptance::Criteria;
use crate::limit::{
    ACCEPTANCE_CRITERION_MAX_CHARS, BRIEF_MAX_CHARS, MILESTONE_GOAL_MAX_CHARS,
    MILESTONE_TITLE_MAX_CHARS, PROJECT_KEY_MAX_CHARS, PROJECT_REPOSITORIES_MAX,
    REPOSITORY_NAME_MAX_CHARS, REPOSITORY_OWNER_MAX_CHARS, TITLE_MAX_CHARS,
};
use crate::onboarding::{
    MILESTONE_TITLE, WORK_TRACKING, milestone_criteria, milestone_goal, tasks,
};
use crate::text;

#[test]
fn milestone_metadata_fits_limits_and_criteria_rules() {
    // Arrange & Act
    let goal = milestone_goal();
    let criteria = milestone_criteria();

    // Assert
    assert_eq!(MILESTONE_TITLE, "Sync onboarding");
    assert!(MILESTONE_TITLE.chars().count() <= MILESTONE_TITLE_MAX_CHARS);
    assert!(goal.chars().count() <= MILESTONE_GOAL_MAX_CHARS);
    assert_eq!(criteria.len(), 1);
    assert!(Criteria::new(&criteria).is_ok());
}

#[test]
fn project_without_repositories_gets_one_unassigned_task() {
    // Arrange
    let key = "acme";

    // Act
    let planned = tasks(key, &[]);

    // Assert
    assert_eq!(planned.len(), 1);
    let task = &planned[0];
    assert_eq!(task.repository, None);
    assert_eq!(
        task.title,
        "Add Sync work tracking to the agent instructions"
    );
    assert!(
        task.brief
            .contains("each repository this project's work is done in")
    );
    assert!(task.brief.contains("`acme`"));
    assert!(Criteria::new(&task.acceptance_criteria).is_ok());
}

#[test]
fn project_with_one_repository_gets_one_task_naming_it() {
    // Arrange
    let repositories = vec![String::from("acme/docs")];

    // Act
    let planned = tasks("acme", &repositories);

    // Assert
    assert_eq!(planned.len(), 1);
    let task = &planned[0];
    assert_eq!(task.repository.as_deref(), Some("acme/docs"));
    assert_eq!(
        task.title,
        "Add Sync work tracking to the agent instructions of acme/docs"
    );
    assert!(task.brief.contains("`acme/docs`"));
    assert!(task.brief.contains("`acme`"));
    assert!(
        task.acceptance_criteria[1].contains("`acme`")
            && task.acceptance_criteria[1].contains("the MCP server that serves it")
    );
    assert!(Criteria::new(&task.acceptance_criteria).is_ok());
}

#[test]
fn project_with_twenty_max_length_repositories_stays_within_limits() {
    // Arrange
    let max_key = "k".repeat(PROJECT_KEY_MAX_CHARS);
    let max_owner = "o".repeat(REPOSITORY_OWNER_MAX_CHARS);
    let max_name = "r".repeat(REPOSITORY_NAME_MAX_CHARS);
    let repositories: Vec<String> = (0..PROJECT_REPOSITORIES_MAX)
        .map(|index| format!("{max_owner}/{}{index:02}", &max_name[..max_name.len() - 2]))
        .collect();

    // Act
    let planned = tasks(&max_key, &repositories);

    // Assert
    assert_eq!(planned.len(), PROJECT_REPOSITORIES_MAX);
    for (task, repo) in planned.iter().zip(&repositories) {
        assert_eq!(task.repository.as_deref(), Some(repo.as_str()));
        assert_eq!(text::line(&task.title), task.title);
        assert!(task.title.chars().count() <= TITLE_MAX_CHARS);
        assert!(task.brief.chars().count() <= BRIEF_MAX_CHARS);
        assert!(Criteria::new(&task.acceptance_criteria).is_ok());
        for criterion in &task.acceptance_criteria {
            assert!(criterion.chars().count() <= ACCEPTANCE_CRITERION_MAX_CHARS);
        }
    }
}

#[test]
fn every_brief_renders_the_work_tracking_points_and_points_to_the_setup_prompt() {
    // Arrange
    let repositories = vec![String::from("acme/docs")];

    // Act
    let named = tasks("acme", &repositories);
    let unnamed = tasks("acme", &[]);

    // Assert
    for task in named.iter().chain(&unnamed) {
        assert!(task.brief.contains(WORK_TRACKING), "{}", task.brief);
        assert!(
            task.brief
                .contains("The `setup_repository` prompt of Sync's MCP server"),
            "{}",
            task.brief
        );
        assert!(task.brief.contains("holds no token"), "{}", task.brief);
    }
    assert_eq!(WORK_TRACKING.matches("\n- ").count() + 1, 7);
    assert!(WORK_TRACKING.starts_with("- Stop before changing anything"));
}

#[test]
fn the_work_tracking_points_finish_after_the_merge_and_hold_a_claim_that_waits_for_it() {
    // Arrange
    let rules = [
        "Finish with `finish_task` once the change has merged",
        "a checkpoint, research, and a review land nothing and need no merge",
        "keep the claim of work that only waits for a review or a person's merge, marked held \
         with `add_note`'s `held_until`",
    ];

    for rule in rules {
        // Act & Assert
        assert!(WORK_TRACKING.contains(rule), "{rule}: {WORK_TRACKING}");
    }
}
