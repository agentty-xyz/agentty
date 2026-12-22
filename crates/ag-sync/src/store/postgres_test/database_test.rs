//! A database of its own for each test, on the throwaway Postgres that
//! `container/test-db.sh start` runs. The address comes from
//! `AGENTTY_TEST_DATABASE_URL` and defaults to the one that script publishes.
//! A test never skips: without a server it fails and says how to start one.

use std::str::FromStr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

/// The address `container/test-db.sh` publishes.
const DEFAULT_DATABASE_URL: &str = "postgres://postgres:postgres@127.0.0.1:54330/postgres";

/// The SQLSTATE of a check violation.
pub(crate) const CHECK_VIOLATION: &str = "23514";

/// How many databases this process created, which keeps their names apart.
static CREATED: AtomicU32 = AtomicU32::new(0);

/// A new, empty database that the test owns until it calls
/// [`TestDatabase::remove`]. A test that panics leaves its database for the
/// server's next stop to remove.
pub(crate) struct TestDatabase {
    name: String,
    url: String,
}

impl TestDatabase {
    /// Creates the database.
    pub(crate) async fn create() -> Self {
        let url = std::env::var("AGENTTY_TEST_DATABASE_URL")
            .unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_owned());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let name = format!(
            "ag_sync_test_{}_{}_{nanos}",
            std::process::id(),
            CREATED.fetch_add(1, Ordering::Relaxed),
        );
        let mut administrator = administrator(&url).await;
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut administrator)
            .await
            .expect("create the test database");

        Self { name, url }
    }

    /// Drops the database.
    pub(crate) async fn remove(self) {
        let mut administrator = administrator(&self.url).await;
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        )))
        .execute(&mut administrator)
        .await
        .expect("drop the test database");
    }

    /// Returns the URL of the database.
    pub(crate) fn url(&self) -> String {
        let server = self
            .url
            .rsplit_once('/')
            .map_or(self.url.as_str(), |(server, _)| server);

        format!("{server}/{}", self.name)
    }

    /// Returns the options that connect to the database.
    pub(crate) fn options(&self) -> PgConnectOptions {
        PgConnectOptions::from_str(&self.url)
            .expect("the test Postgres address is a Postgres URL")
            .database(&self.name)
    }
}

/// Connects to the server's maintenance database.
async fn administrator(url: &str) -> PgConnection {
    PgConnection::connect(url)
        .await
        .expect("connect to the test Postgres; start it with `container/test-db.sh start`")
}

/// Returns the SQLSTATE of `statement` run on `connection`, if it fails.
pub(crate) async fn sqlstate(connection: &mut PgConnection, statement: &str) -> Option<String> {
    sqlx::raw_sql(AssertSqlSafe(statement.to_owned()))
        .execute(connection)
        .await
        .err()
        .and_then(|error| {
            error
                .as_database_error()
                .and_then(|database| database.code().map(|code| code.to_string()))
        })
}

/// Declares tests that each run in a database of their own, which they drop
/// afterwards: the function names the binding that holds the database's
/// connect options, and its body is the test.
macro_rules! database_test {
    ($(async fn $name:ident($options:ident) -> TestResult $body:block)*) => {$(
        #[tokio::test]
        async fn $name() -> TestResult {
            let database = $crate::store::postgres::tests::database_test::TestDatabase::create().await;
            let $options = database.options();

            let outcome: TestResult = async $body.await;
            database.remove().await;

            outcome
        }
    )*};
}

pub(crate) use database_test;
