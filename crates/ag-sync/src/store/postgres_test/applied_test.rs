//! The migrations a database already holds are never edited: a database that
//! another service migrated starts this store with nothing new to apply and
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
const PINNED: [(i64, &str); 34] = [
    (1, "31aed9234e7f6d43477063eec46d7229a5f2cac130c606b25a721e8b932e584ab6e0600088a4caaead1f672565201c4b"),
    (2, "15ecc45b91267937e71f4c4cb3afa3982886d2e231fba78322d2d3fecf112acc62ec6ef8238dde965f1153ef600fbd51"),
    (3, "9f4d083719883414f63f63bef9e85e6302f6b7bcae944c526f6df34cfeb99ccf486b020fb4346fad77e8baa5d826ba92"),
    (4, "4e283b7b4d9047ea2d6cd320f2550bf6e72585eaf7c2818c5e97cd6ec4d2c5b3623fe2400dad95428b00951e48d4bcd8"),
    (5, "e70e901685ae8d8e946f0cecf06556c0b98b938732a7740409535ce79425d95d36bfb4158e01c0b6906bbf89db351141"),
    (6, "ca415f8bbffbd247bca8ae48e68a46748ba31e5ae91ccc4665f8f6d166372fdfcedf2cc05743717b220baadbbbaf3bb2"),
    (7, "8d9bc7cf52ea08b3356dc0bdaf06a59d49e28cd342a7bfa188732d154960d577637cb0e368e9db81693b3e2adc929563"),
    (8, "66425f78f3a7d0ed8c6174737d6375eeac1b91db4f6705cf7e6f5120835c42d1a62d4c37fd5b00cb3aca4a6d5d01abd0"),
    (9, "fe96f0a10da01f0ef47fccac0bd729e37a448e06006b1f69e09bf10800a27972ad0e6ee239775b1115f5ea04a93654c3"),
    (10, "a49344189b3e0ba6070f8e266ff06e6e91b683dedab00b495d65041d830864fbacbb3b05bbac5cc22493750ceaf63dde"),
    (11, "6b341964a354fe66016e4043f270fbd29bff4daa3ddad615d08e26f2a48acd663e2619f59ffc8a4f56acd21b0a754eda"),
    (12, "5545fb326ef5796238c0d086f80a10696395fee38ff858a3fa07cfd4a65ebc285d58a0e85abf490176332eeecc25884f"),
    (13, "f3cf923cf7de59b8d398d23b9700bf6579c0538ba3de7b2594149f2519e5ad115bf633b1b752de47e37849f2451475d3"),
    (14, "dd193e4686ce3398e923b93d23323e260df30a615faad6aabfcb90e20fc35f783064ec4350bce55c95ee8fa25fb6f8c4"),
    (15, "1d1db64f6ab383ccb958d6bf4fa02f6162046527e435deeaf1c0768a8329ed681c98ef8629f016a038c2a8b97f857b6f"),
    (16, "e192b80e876f5b4268e7ae4ced07b093fb178e2706d5a479cdec45bc08ac3768d4138aaaffcff660a94230bd5b67d770"),
    (17, "0a5f7d78f8545ec6ebc46eda61183a51f0e1b0348739c72670378a80a12d9d872f003a440aa83b27748189e966f4970f"),
    (18, "c9fd9e6e2e08bff25fe79cfee0b5faba953959390891d425a9cfd89ee9c690bcb234301ea073f95a81c1cde8162427f8"),
    (19, "70668551815e13e6c627922abc6d0f444ef937226a0c01a4e7490c44af8932ec03a576458e3ab12897e054962efef9ab"),
    (20, "f77c6940844c3c984ee084691eb04c954e6e056fe68e814e59219af08ec34475aeed4263b79aa75067b757c9712a8b95"),
    (21, "a5400c5de160e867be4f10bc25429ab30682e0ed3a4a27c664922be7f8575099d6b6c997996c96d12f1c8b2b9d0bbb56"),
    (22, "b32b027757cd7ecc2cd4665acd43a252c6810df4cf5f6db32e4cbec64cd4bfd1f32b73337d0f2bf876d4784721fe27ec"),
    (23, "32ae79e25cbd395f21056fc396d8b40f9c7c13e7ddc1d4f8ef14c828ebff49d33fb42751c5008d92b65432f5571f7f23"),
    (24, "2e43c67f78db29fda3ab1eda20bde16f2c1e8fd4c8edd9a78c7dd1aa7d55c00eb932500123d52e4b70e1acf6f32d6674"),
    (25, "1b0c90e2c83704183e19a4d9428fb0ba141612a1c1fc4cdf4a48be2ba4b4352f780193a9e280dd050351145eb2eb3514"),
    (26, "310d8fe15fc597e07bde785e4d23b680085bac1d950969aa879e729275adab7fc7745a00ac2ac302caa7b0a5fb16f266"),
    (27, "df8d3cb1e5cd6f3d1c7915d6b7f5e1ca035d6c8b4ced95175d9a65bf1e513b05621180aa3ebec594e303695e13324572"),
    (28, "853335ddd3c7fda34a7e99d21287da54e5d9ecfd18a4fc6e4872dc1d83dda909cc5373b840d90b558e8cf4690dbc38e9"),
    (29, "dc5c379da8f5ef4fe591e37231f94371a9de5ee313acea825aa9858903ea696d8fbea88032efb6d3f20df09ad3133c9b"),
    (30, "38f8da2391c336d8785364acb5fc276510d267b0ef529665ae82a8ca80acb52d90c325b218b7ab79932147f21d59cabf"),
    (31, "140e154504ee4a9974afc075266634d657cebd93d09d96df3efef0afeabf62fb132d06d6b8804c44e3bd433808c1a705"),
    (32, "ebea2c2ff8e9ed1f6a8ae48a604fff8a518df556399f796be3e4422aebb365f9ebcfb831103734c0a1765ec03db63b50"),
    (33, "a936f0ecd72faed07f2c56e01a7e9721ae2bc10e6deb859a0246dd49f299fa5df57ccaedc5e2d3c6a9c870a61f43a569"),
    (34, "53eef0cb518c7c764cbec2ffb50af17bbe9fe553631e43e364cb0557fea15426945f70bc5b8765ba8e9dcc15abb0c4e6"),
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
