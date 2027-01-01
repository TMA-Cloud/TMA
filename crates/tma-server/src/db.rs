//! The Postgres pool, the startup migration runner and how timestamps are read.

use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgTypeInfo, PgValueRef};
use sqlx::{Decode, Postgres, Type};

/// A `timestamptz` value: bind `at.to_sqlx()`, and mark a row field
/// `#[sqlx(try_from = "Ts")]` (or `"OptTs"` when the column may be NULL) to read
/// it as a `jiff::Timestamp`, which sqlx does not know itself.
pub use jiff_sqlx::{Timestamp as Ts, ToSqlx};

/// A nullable `timestamptz` column, read into an `Option<jiff::Timestamp>` field.
pub struct OptTs(Option<Ts>);

impl Type<Postgres> for OptTs {
    fn type_info() -> PgTypeInfo {
        Ts::type_info()
    }

    fn compatible(ty: &PgTypeInfo) -> bool {
        Ts::compatible(ty)
    }
}

impl<'r> Decode<'r, Postgres> for OptTs {
    fn decode(value: PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        Ok(Self(Option::<Ts>::decode(value)?))
    }
}

impl From<OptTs> for Option<jiff::Timestamp> {
    fn from(value: OptTs) -> Self {
        value.0.map(Ts::to_jiff)
    }
}

include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

/// Arbitrary constant: serialises migrations across replicas starting together.
const MIGRATION_LOCK_KEY: i64 = 7_261_900_001;

/// A pool for DATABASE_URL; sqlx ignores (and logs) parameters it does not know.
pub async fn connect(url: &str, max_connections: u32) -> Result<PgPool> {
    let options = PgConnectOptions::from_str(url)
        .context("DATABASE_URL must be a URL such as postgresql://user:password@host:5432/database")?
        .application_name("tma-cloud");
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(300))
        .connect_with(options)
        .await
        .context("Failed to connect to Postgres")?;
    Ok(pool)
}

/// Apply every embedded migration not yet recorded, each atomically, under an advisory lock.
pub async fn run_migrations(pool: &PgPool) -> Result<()> {
    let mut conn = pool.acquire().await?;
    sqlx::query("SELECT pg_advisory_lock($1)").bind(MIGRATION_LOCK_KEY).execute(&mut *conn).await?;
    let result = apply_pending(&mut conn).await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(MIGRATION_LOCK_KEY).execute(&mut *conn).await;
    result
}

async fn apply_pending(conn: &mut sqlx::PgConnection) -> Result<()> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS migrations (
           version VARCHAR(255) PRIMARY KEY,
           applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
         )",
    )
    .execute(&mut *conn)
    .await?;
    let applied: Vec<String> = sqlx::query_scalar("SELECT version FROM migrations").fetch_all(&mut *conn).await?;
    for (version, sql) in MIGRATIONS {
        if applied.iter().any(|v| v == version) {
            continue;
        }
        tracing::info!(version, "Applying migration");
        // One transaction, so a crash can't leave a migration applied but unrecorded.
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(*sql))
            .execute(&mut *tx)
            .await
            .with_context(|| format!("Migration {version} failed"))?;
        sqlx::query("INSERT INTO migrations(version) VALUES($1)").bind(version).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    Ok(())
}
