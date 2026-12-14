//! The migrations a database already holds are never edited: a database that
//! another process migrated starts this store with nothing new to apply and
//! every row it had. The pins are the checksums that such databases hold in
//! `_sqlx_migrations`, written here independently of the files.

use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

use super::database_test::database_test;
use crate::store::Store;
use crate::store::contract::support_test::{TestResult, key, new_task, seed};
use crate::store::postgres::PostgresStore;
use crate::store::postgres::store::MIGRATOR;

/// Each migration's version and the SHA-384 checksum of its file, as sqlx
/// records it in `_sqlx_migrations`. A database that applied a migration
/// refuses to start against a file whose checksum differs, so a change of a
/// byte in a migration, or a migration that replaces one, fails here before it
/// can reach such a database. Add the line of a new migration; never change
/// one.
const PINNED: [(i64, &str); 5] = [
    (1, "38b9afc7e2cc0330d6949088888de9f22343e40ee8fc37de4ba9c42842238ba26a5dec4e30c4a3406a8f20a6a9eb9907"),
    (2, "53eef0cb518c7c764cbec2ffb50af17bbe9fe553631e43e364cb0557fea15426945f70bc5b8765ba8e9dcc15abb0c4e6"),
    (3, "90ae0cac0fb4bc916416257e1e7d5a9299929c3458515da0f6084ebe65f5d332994ecbea557dd729387b97e0dadb233b"),
    (4, "60165dfdcdcb138ef6f14cfce2b0ea88687756b5ed91dc9771f7582e60b2d2f578fc9e8a4ea6c9d2a4f758e971d31bf5"),
    (5, "ebdc1eed1b27cf17bc1c74acf5adff9fa8ef89da7a635c3ef6b5ad3575ec9f5c1d71cee35f8e31dda95d39bb02745c71"),
];

#[test]
fn every_migration_keeps_its_version_and_checksum() {
    // Arrange
    let embedded: Vec<(i64, String)> = MIGRATOR
        .iter()
        .map(|migration| (migration.version, hex::encode(migration.checksum.as_ref())))
        .collect();

    // Act
    let pinned = pinned();

    // Assert
    assert_eq!(embedded, pinned);
}

/// Returns [`PINNED`] as owned values.
fn pinned() -> Vec<(i64, String)> {
    PINNED
        .iter()
        .map(|(version, checksum)| (*version, (*checksum).to_owned()))
        .collect()
}

/// Returns what `_sqlx_migrations` holds, in order.
async fn recorded(
    connection: &mut PgConnection,
) -> Result<Vec<(i64, String, bool, i64, String)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT version, encode(checksum, 'hex') AS checksum, success, execution_time, \
         installed_on::text AS installed_on FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(connection)
    .await?;

    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("version")?,
                row.try_get("checksum")?,
                row.try_get("success")?,
                row.try_get("execution_time")?,
                row.try_get("installed_on")?,
            ))
        })
        .collect()
}

/// Creates `_sqlx_migrations` as sqlx does and records every migration with
/// its pinned checksum after running its file, which is what the service
/// that migrated a database earlier left there.
async fn migrated_as_before(connection: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        "CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY, description TEXT NOT NULL, \
         installed_on TIMESTAMPTZ NOT NULL DEFAULT now(), success BOOLEAN NOT NULL, checksum \
         BYTEA NOT NULL, execution_time BIGINT NOT NULL)",
    )
    .execute(&mut *connection)
    .await?;
    for (migration, (version, checksum)) in MIGRATOR.iter().zip(PINNED) {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "BEGIN;\n{}\nCOMMIT;",
            migration.sql.as_str()
        )))
        .execute(&mut *connection)
        .await?;
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
             execution_time) VALUES ($1, $2, TRUE, decode($3, 'hex'), 1)",
        )
        .bind(version)
        .bind(migration.description.as_ref())
        .bind(checksum)
        .execute(&mut *connection)
        .await?;
    }

    Ok(())
}

database_test! {
async fn a_database_recorded_with_the_pinned_checksums_applies_nothing_and_keeps_its_data(options) -> TestResult {
    // Arrange: a database migrated and recorded by the pinned checksums
    // alone, never by this store, and a task in it.
    let mut connection = PgConnection::connect_with(&options).await?;
    migrated_as_before(&mut connection).await?;
    let before = recorded(&mut connection).await?;
    let first = PostgresStore::connect_with(options.clone()).await?;
    seed(&first).await?;
    first.create_task(&key()?, new_task("Kept")?).await?;
    first.close().await;

    // Act
    let store = PostgresStore::connect_with(options).await?;
    let view = store.task(&key()?, 1, None).await?;
    store.close().await;
    let after = recorded(&mut connection).await?;
    connection.close().await?;

    // Assert: the same rows, none of them rewritten or added, and the task as
    // it was.
    assert_eq!(before.len(), PINNED.len());
    assert_eq!(before, after);
    assert_eq!(view.entry.task.title, "Kept");

    Ok(())
}
}
