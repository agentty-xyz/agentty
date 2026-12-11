//! Smoke test for the throwaway Postgres with pgvector that database tests use.
//!
//! Start the server with `container/test-db.sh start`. The test reads its
//! address from `AGENTTY_TEST_DATABASE_URL` and falls back to the address that
//! script publishes. It never skips: without a server it fails and says how to
//! start one.

use sqlx::Connection;
use sqlx::postgres::PgConnection;

/// The address `container/test-db.sh` publishes.
const DEFAULT_DATABASE_URL: &str = "postgres://postgres:postgres@127.0.0.1:54330/postgres";

fn database_url() -> String {
    std::env::var("AGENTTY_TEST_DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string())
}

#[tokio::test]
async fn postgres_offers_the_vector_extension() {
    // Arrange
    let mut connection = PgConnection::connect(&database_url())
        .await
        .expect("connect to the test Postgres; start it with `container/test-db.sh start`");

    // Act
    sqlx::query("CREATE EXTENSION IF NOT EXISTS vector")
        .execute(&mut connection)
        .await
        .expect("create the vector extension");

    let installed: String =
        sqlx::query_scalar("SELECT extname FROM pg_extension WHERE extname = 'vector'")
            .fetch_one(&mut connection)
            .await
            .expect("the vector extension is installed");
    let distance: f64 =
        sqlx::query_scalar("SELECT ('[1,2,3]'::vector <-> '[1,2,5]'::vector)::float8")
            .fetch_one(&mut connection)
            .await
            .expect("compare two vectors");

    // Assert
    assert_eq!(installed, "vector");
    assert!((distance - 2.0).abs() < 1e-6);
}
