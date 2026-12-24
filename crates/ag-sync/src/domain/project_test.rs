use ag_sync_types::model;

use crate::body::CreateProject;
use crate::domain::activity::DAY_MS;
use crate::domain::project::{Holdings, Project, ProjectKey, check_quota, listing};
use crate::domain::refusal::Refusal;
use crate::service::test_support::actor;

fn request(key: &str, name: &str, repositories: &[&str]) -> CreateProject {
    CreateProject {
        actor: actor(),
        key: key.to_owned(),
        name: name.to_owned(),
        repositories: repositories.iter().map(|name| (*name).to_owned()).collect(),
    }
}

#[test]
fn keys_take_lowercase_letters_digits_and_three_marks() {
    // Arrange
    let valid = ["a", "0", "acme", "web-2.0_beta", &"k".repeat(63)];

    for key in valid {
        // Act
        let parsed = ProjectKey::parse(key);

        // Assert
        assert_eq!(
            parsed.map(|key| key.as_str().to_owned()),
            Ok(key.to_owned())
        );
    }
}

#[test]
fn keys_refuse_everything_else() {
    // Arrange
    let invalid = [
        "",
        "-web",
        ".web",
        "_web",
        "Web",
        "web app",
        "wéb",
        &"k".repeat(64),
    ];

    for key in invalid {
        // Act
        let parsed = ProjectKey::parse(key);

        // Assert
        assert_eq!(
            parsed,
            Err(Refusal::Invalid(
                "key must be 1 to 63 characters of a-z, 0-9, '.', '_', and '-', starting with a \
                 letter or digit"
                    .to_owned()
            )),
            "{key:?}"
        );
    }
}

#[test]
fn projects_belong_to_their_owner_keep_their_creator_clean_their_text_and_answer_their_api_form()
-> Result<(), Refusal> {
    // Arrange
    let request = request("acme", " Acme\n", &[" acme/app", "Acme/App", "acme/web"]);

    // Act
    let project = Project::new(7, &request, 1_000)?;

    // Assert
    assert_eq!(project.id.owner, 7);
    assert_eq!(project.created_by, actor().github_id);
    assert_ne!(project.created_by, project.id.owner);
    assert_eq!(
        project.to_api(),
        model::Project {
            agents_decide: true,
            created_at_ms: 1_000,
            key: "acme".to_owned(),
            name: "Acme".to_owned(),
            repositories: vec!["acme/app".to_owned(), "acme/web".to_owned()],
        }
    );

    Ok(())
}

#[test]
fn projects_name_the_field_outside_its_limits() {
    // Arrange
    let cases = [
        (request("Bad", "Name", &[]), "key must be"),
        (request("ok", "", &[]), "name must be 1 to 100 characters"),
        (
            request("ok", "Name", &["github.com/acme/app"]),
            "repositories must name a GitHub repository",
        ),
    ];

    for (request, expected) in cases {
        // Act
        let project = Project::new(7, &request, 1_000);

        // Assert
        assert!(
            matches!(&project, Err(Refusal::Invalid(message)) if message.starts_with(expected)),
            "{project:?}"
        );
    }
}

#[test]
fn an_agent_creates_projects_below_both_limits_and_a_refusal_names_the_one_reached() {
    // Arrange
    let holdings = |owned, created_that_day| Holdings {
        created_that_day,
        owned,
    };
    let owns = |owned: usize| {
        Err(Refusal::LimitReached(format!(
            "This account owns {owned} projects, and an agent creates one only for an account \
             that owns fewer than 10"
        )))
    };
    let created = |created: usize| {
        Err(Refusal::LimitReached(format!(
            "This account created {created} projects today, and an agent creates one only for an \
             account that created fewer than 3 in the UTC day. The next day starts at \
             1970-01-02T00:00:00Z"
        )))
    };
    let cases = [
        (holdings(0, 0), Ok(())),
        (holdings(9, 2), Ok(())),
        (holdings(10, 0), owns(10)),
        (holdings(12, 5), owns(12)),
        (holdings(9, 3), created(3)),
        (holdings(0, 4), created(4)),
    ];

    for (holdings, expected) in cases {
        // Act
        let decided = check_quota(holdings, DAY_MS - 1);

        // Assert
        assert_eq!(decided, expected, "{holdings:?}");
    }
}

#[test]
fn a_repository_is_listed_by_the_projects_that_hold_it_without_regard_to_case() {
    // Arrange
    let at = |key: &str, repositories: &[&str]| {
        Project::new(1, &request(key, "Name", repositories), 0).expect("a project")
    };
    let projects = [
        at("acme", &["acme/app", "acme/web"]),
        at("site", &["acme/site"]),
        at("docs", &["Acme/Web"]),
        at("empty", &[]),
    ];

    // Act
    let keys = |repository: &str| -> Vec<String> {
        listing(&projects, repository)
            .iter()
            .map(|project| project.id.key.as_str().to_owned())
            .collect()
    };

    // Assert
    assert_eq!(keys("acme/web"), ["acme", "docs"]);
    assert_eq!(keys("ACME/SITE"), ["site"]);
    assert_eq!(keys("acme/unlisted"), Vec::<String>::new());
}
