//! Tests of the migration that deletes the saved platform sign-in, on
//! database files as v0.25.0 left them.

use super::legacy_support::{file_holds, legacy_pool, settings, v0_25_0_file};
use crate::connection::Database;

/// The access token of a saved sign-in.
const ACCESS_TOKEN: &str = "agp_70ce270ce270ce270ce270ce270ce270ce270ce2";

#[tokio::test]
async fn updating_a_signed_in_v0_25_0_database_deletes_only_the_sign_in() {
    // Arrange
    let file = v0_25_0_file(
        r#"
INSERT INTO setting (name, value) VALUES
    ('ActiveTab', 'Platform'),
    ('PlatformSignIn',
     '{"access_token":"agp_70ce270ce270ce270ce270ce270ce270ce270ce2","keep_on":true,"platform_url":"https://platform.example"}'),
    ('Theme', 'green');
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO project_setting (project_id, name, value) VALUES (1, 'PlatformSignIn', 'kept');
INSERT INTO session (id, model, base_branch, status, project_id)
VALUES ('session', 'gpt-6.1-sol', 'main', 'Review', 1);
"#,
    )
    .await;
    let held_before = file_holds(&file.path, ACCESS_TOKEN);

    // Act
    let database = Database::open(&file.path).await.expect("updated database");

    // Assert
    let pool = database.pool();
    assert_eq!(
        settings(pool).await,
        [("ActiveTab", "Platform"), ("Theme", "green")]
            .map(|(name, value)| (name.to_string(), value.to_string()))
    );
    let kept = sqlx::query_as::<_, (String, String, String, String)>(
        r"
SELECT session.id, session.status, project.path, project_setting.value
FROM session
JOIN project ON project.id = session.project_id
JOIN project_setting ON project_setting.project_id = project.id
",
    )
    .fetch_all(pool)
    .await
    .expect("kept rows");
    assert_eq!(
        kept,
        [("session", "Review", "project", "kept")].map(|(id, status, path, value)| (
            id.into(),
            status.into(),
            path.into(),
            value.into()
        ))
    );
    // Closing the database writes its log back into the file.
    pool.close().await;
    let held_after = file_holds(&file.path, ACCESS_TOKEN);
    assert_eq!((held_before, held_after), (true, false));
}

#[tokio::test]
async fn updating_deletes_a_sign_in_of_any_shape() {
    // Arrange: signed out, damaged in two ways, JSON of another shape, and a
    // sign-in without `keep_on`.
    let values = [
        "",
        "not json",
        r#"{"access_token":"token","keep_on":true"#,
        "[true]",
        r#"{"access_token":"token","platform_url":"https://platform.example"}"#,
    ];

    for value in values {
        let file = v0_25_0_file("").await;
        let pool = legacy_pool(&file.path).await;
        sqlx::query("INSERT INTO setting (name, value) VALUES ('PlatformSignIn', ?)")
            .bind(value)
            .execute(&pool)
            .await
            .expect("v0.25.0 sign-in");
        pool.close().await;

        // Act
        let database = Database::open(&file.path).await.expect("updated database");

        // Assert
        assert_eq!(settings(database.pool()).await, Vec::new(), "{value}");
    }
}
