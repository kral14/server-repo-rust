use masterdeploy_rust::auth::init_auth_tables;
use sqlx::sqlite::SqlitePoolOptions;
#[tokio::test]
async fn mfa_schema_is_idempotent() {
    let db=SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    for _ in 0..2 {init_auth_tables(&db).await.unwrap();}
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type='table' AND name LIKE 'mfa%'").fetch_one(&db).await.unwrap();
    assert_eq!(count,3);
}
