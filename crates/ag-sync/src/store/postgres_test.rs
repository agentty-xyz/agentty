//! Postgres store tests. Each gets a database of its own on the throwaway
//! server `container/test-db.sh start` runs, which CI starts too; without a
//! reachable server they fail.

#[path = "postgres_test/adapter_test.rs"]
mod adapter_test;
#[path = "postgres_test/applied_test.rs"]
mod applied_test;
#[path = "postgres_test/block_wait_test.rs"]
mod block_wait_test;
#[path = "postgres_test/contract_test.rs"]
mod contract_test;
#[path = "postgres_test/database_test.rs"]
mod database_test;
#[path = "postgres_test/decided_test.rs"]
mod decided_test;
#[path = "postgres_test/dropped_idea_test.rs"]
mod dropped_idea_test;
#[path = "postgres_test/failure_test.rs"]
mod failure_test;
#[path = "postgres_test/notice_test.rs"]
mod notice_test;
#[path = "postgres_test/record_test.rs"]
mod record_test;
#[path = "postgres_test/research_test.rs"]
mod research_test;
#[path = "postgres_test/review_schedule_test.rs"]
mod review_schedule_test;
#[path = "postgres_test/review_task_test.rs"]
mod review_task_test;
#[path = "postgres_test/schema_test.rs"]
mod schema_test;
#[path = "postgres_test/usage_test.rs"]
mod usage_test;
