//! Postgres: connections, transactions that start over, the order of locks, and the wake-ups that
//! running copies of this server send each other.
use crate::error::{Error, Result};
use sqlx::{
    PgConnection, PgPool, Postgres, Transaction,
    postgres::{PgConnectOptions, PgListener, PgPoolOptions},
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    str::FromStr,
    time::Duration,
};

static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!();

// Pieces of SQL. Every time that two copies compare comes from the database's clock.

/// Seconds since 1970, when the statement started.
macro_rules! epoch {
    () => {
        "floor(extract(epoch FROM statement_timestamp()))::bigint"
    };
}
/// A time as Ting stores and shows it: RFC 3339 in UTC with microseconds, so it sorts as text.
macro_rules! stamp {
    ($time:literal) => {
        concat!(
            "to_char(",
            $time,
            r#" AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#
        )
    };
}
/// The stamp of one or three calendar months ago.
macro_rules! months_ago {
    ($months:literal) => {
        concat!(
            "to_char((statement_timestamp() AT TIME ZONE 'UTC') - interval '",
            $months,
            r#" months','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#
        )
    };
}

/// Runs the expression in one transaction and stores its changes if it returns `Ok`. When Postgres
/// refuses the transaction because of another one, it runs again, three times at most. So the
/// expression must not do anything outside the database, and never ask Accounts or Apps.
macro_rules! transaction {
    ($db:expr, |$tx:ident| $body:expr) => {
        async {
            let mut attempt = 1;
            loop {
                let mut $tx = $db.begin().await?;
                let outcome: $crate::error::Result<_> = async { $body }.await;
                let outcome = match outcome {
                    Ok(value) => $tx
                        .commit()
                        .await
                        .map(|()| value)
                        .map_err($crate::error::Error::from),
                    Err(error) => {
                        let _ = $tx.rollback().await;
                        Err(error)
                    }
                };
                match outcome {
                    Err(error) if error.again && attempt < 3 => attempt += 1,
                    outcome => break outcome,
                }
            }
        }
        .await
    };
}

#[derive(Clone)]
pub struct Db {
    /// For requests and timers.
    pool: PgPool,
    /// One connection of its own for LISTEN, so that a busy pool never delays wake-ups.
    listen: PgPool,
}
impl Db {
    /// `connections` is the most this copy opens, the one for LISTEN included.
    pub fn new(url: &str, connections: u32) -> anyhow::Result<Self> {
        anyhow::ensure!(
            connections >= 2,
            "TING_DATABASE_CONNECTIONS must be 2 or more: one connection only listens"
        );
        let options = PgConnectOptions::from_str(url)
            .map_err(|_| anyhow::anyhow!("DATABASE_URL is not a valid Postgres address"))?
            .application_name("ting-server");
        let pool = PgPoolOptions::new()
            .max_connections(connections - 1)
            .acquire_timeout(Duration::from_secs(5))
            .after_connect(|connection, _| {
                Box::pin(async move {
                    // A copy that vanishes inside a transaction must not keep its locks for long.
                    sqlx::raw_sql(
                        "SET synchronous_commit TO on; SET lock_timeout TO '10s';
                         SET statement_timeout TO '60s';
                         SET idle_in_transaction_session_timeout TO '15s'",
                    )
                    .execute(connection)
                    .await?;
                    Ok(())
                })
            })
            .connect_lazy_with(options.clone());
        let listen = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(options);
        Ok(Self { pool, listen })
    }
    /// For a single statement outside a transaction.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
    pub async fn begin(&self) -> Result<Transaction<'static, Postgres>> {
        Ok(self.pool.begin().await?)
    }
    /// Hears the wake-ups of all copies, from now on.
    pub async fn listen(&self) -> Result<PgListener> {
        let mut listener = PgListener::connect_with(&self.listen).await?;
        listener.eager_reconnect(false);
        listener.listen("ting_wake").await?;
        Ok(listener)
    }
    /// Brings the tables up to date. Only `ting-server migrate` does this.
    pub async fn migrate(&self) -> anyhow::Result<()> {
        let mut connection = self.pool.acquire().await?;
        sqlx::raw_sql("SET statement_timeout TO 0")
            .execute(&mut *connection)
            .await?;
        MIGRATIONS.run_direct(None, &mut *connection, false).await?;
        // The setting belongs to this connection, so it does not go back to the pool.
        connection.close().await?;
        Ok(())
    }
    /// Fails if a table change that this version needs is missing. Newer ones are fine: during an
    /// update the old version keeps running for some minutes.
    pub async fn require_migrated(&self) -> anyhow::Result<()> {
        let known: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
            .fetch_one(&self.pool)
            .await?;
        let done: Vec<i64> = if known {
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
                .fetch_all(&self.pool)
                .await?
        } else {
            vec![]
        };
        anyhow::ensure!(
            MIGRATIONS
                .iter()
                .all(|migration| done.contains(&migration.version)),
            "The database is not ready for this version. Run `ting-server migrate` first."
        );
        Ok(())
    }
    /// Whether `ting-move-data --practice` made this database. Its people are real, so nothing may
    /// reach them from here.
    pub async fn is_practice(&self) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT COALESCE((SELECT (summary::jsonb->>'practice')::boolean FROM data_moves ORDER BY id DESC LIMIT 1),false)")
            .fetch_one(&self.pool)
            .await?)
    }
    /// Whether the database answers within two seconds.
    pub async fn answers(&self) -> bool {
        let question = sqlx::query("SELECT 1").execute(&self.pool);
        matches!(
            tokio::time::timeout(Duration::from_secs(2), question).await,
            Ok(Ok(_))
        )
    }
    pub async fn close(&self) {
        self.pool.close().await;
        self.listen.close().await;
    }
}

// Locks are always taken in this order, so that two transactions cannot wait for each other: the
// idempotency key, then recipients sorted by ID, then everything else.

/// Waits until no other transaction works on the same key. The parts contain no line breaks.
pub async fn lock_key(tx: &mut PgConnection, parts: &[&str]) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(parts.join("\n"))
        .execute(tx)
        .await?;
    Ok(())
}
/// Takes a key without waiting. `false` means that another copy is doing this work right now.
pub async fn try_lock_key(tx: &mut PgConnection, parts: &[&str]) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))")
            .bind(parts.join("\n"))
            .fetch_one(tx)
            .await?,
    )
}
/// Locks the recipients until the transaction ends. Everybody who changes tings, deliveries,
/// preferences, subscriptions or the schedule of a recipient does this first. Returns the
/// database's time in seconds, read after the locks were there.
pub async fn lock_recipients<S: AsRef<str>>(
    tx: &mut PgConnection,
    ctx: &str,
    recipients: &[S],
) -> Result<i64> {
    const LOCK: &str = "SELECT count(*),floor(extract(epoch FROM clock_timestamp()))::bigint FROM (SELECT 1 FROM recipients WHERE ctx=$1 AND recipient=ANY($2) ORDER BY recipient FOR UPDATE) locked";
    let mut wanted: Vec<&str> = recipients.iter().map(AsRef::as_ref).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let (locked, now): (i64, i64) = sqlx::query_as(LOCK)
        .bind(ctx)
        .bind(&wanted)
        .fetch_one(&mut *tx)
        .await?;
    if locked == wanted.len() as i64 {
        return Ok(now);
    }
    sqlx::query("INSERT INTO recipients(ctx,recipient) SELECT $1,r FROM unnest($2::text[]) WITH ORDINALITY u(r,n) ORDER BY n ON CONFLICT DO NOTHING")
        .bind(ctx)
        .bind(&wanted)
        .execute(&mut *tx)
        .await?;
    let (locked, now): (i64, i64) = sqlx::query_as(LOCK)
        .bind(ctx)
        .bind(&wanted)
        .fetch_one(tx)
        .await?;
    // Only the row of an anonymous connection is ever deleted, when that connection ends.
    if locked == wanted.len() as i64 {
        Ok(now)
    } else {
        Err(Error::again())
    }
}
/// `lock_key` for several keys of the same kind, always in the same order.
pub async fn lock_keys(tx: &mut PgConnection, kind: &[&str], keys: &[&str]) -> Result<()> {
    let kind = kind.join("\n");
    let keys: Vec<String> = keys.iter().map(|key| format!("{kind}\n{key}")).collect();
    sqlx::query("SELECT pg_advisory_xact_lock(h) FROM (SELECT DISTINCT hashtextextended(k,0) AS h FROM unnest($1::text[]) k ORDER BY h OFFSET 0) sorted")
        .bind(keys)
        .execute(tx)
        .await?;
    Ok(())
}
/// Locks these recipients and returns the times of their next tings, as many as asked for each,
/// always later than the ones before. A recipient that the app may not notify gets none.
pub async fn next_times(
    tx: &mut PgConnection,
    ctx: &str,
    app: &str,
    wanted: &BTreeMap<String, i64>,
) -> Result<HashMap<String, VecDeque<String>>> {
    let mut times = HashMap::new();
    for attempt in 0..2 {
        let (recipients, counts): (Vec<&str>, Vec<i64>) = wanted
            .iter()
            .filter(|(recipient, _)| !times.contains_key(*recipient))
            .map(|(recipient, count)| (recipient.as_str(), *count))
            .unzip();
        if recipients.is_empty() {
            break;
        }
        if attempt == 1 {
            // Every subscription makes this row. Only data from before may still miss it. If another
            // transaction adds it right now, this waits and adds nothing, and then the row is there.
            sqlx::query("INSERT INTO recipients(ctx,recipient) SELECT DISTINCT g.ctx,g.recipient FROM grants g WHERE g.ctx=$1 AND g.app=$2 AND g.recipient=ANY($3) AND (g.active OR g.off_by_recipient) ORDER BY 2 ON CONFLICT DO NOTHING")
                .bind(ctx)
                .bind(app)
                .bind(&recipients)
                .execute(&mut *tx)
                .await?;
        }
        let rows: Vec<(String, Vec<String>)> = sqlx::query_as(concat!(
            "WITH locked AS MATERIALIZED (SELECT recipient FROM recipients WHERE ctx=$1 AND recipient=ANY($2) ORDER BY recipient FOR UPDATE)
             UPDATE recipients r SET last_created=greatest(clock_timestamp(),r.last_created+interval '1 microsecond')+(u.n-1)*interval '1 microsecond'
             FROM locked JOIN unnest($2::text[],$3::bigint[]) u(recipient,n) ON u.recipient=locked.recipient
             WHERE r.ctx=$1 AND r.recipient=locked.recipient
             RETURNING r.recipient,ARRAY(SELECT ",
            stamp!("(r.last_created-(u.n-i)*interval '1 microsecond')"),
            " FROM generate_series(1,u.n) i ORDER BY i)"
        ))
        .bind(ctx)
        .bind(&recipients)
        .bind(counts)
        .fetch_all(&mut *tx)
        .await?;
        for (recipient, stamps) in rows {
            times.insert(recipient, VecDeque::from(stamps));
        }
    }
    Ok(times)
}

// Wake-ups go out when the transaction is stored. They carry IDs only and may get lost; each copy
// also looks for open work every few seconds.

/// Asks the copies that hold these receivers to look for work.
pub async fn wake(tx: &mut PgConnection, receivers: &[String]) -> Result<()> {
    if !receivers.is_empty() {
        sqlx::query("SELECT pg_notify('ting_wake','r:'||r) FROM unnest($1::text[]) r")
            .bind(receivers)
            .execute(tx)
            .await?;
    }
    Ok(())
}
/// Tells every connection that watches this inbox to load it again. Nobody can watch an account
/// that has no receiver, so then nothing is sent.
pub async fn inbox_changed(tx: &mut PgConnection, ctx: &str, recipient: &str) -> Result<()> {
    sqlx::query("SELECT pg_notify('ting_wake','i:'||$2) WHERE EXISTS(SELECT 1 FROM receiver_accounts WHERE ctx=$1 AND recipient=$2)")
        .bind(ctx)
        .bind(recipient)
        .execute(tx)
        .await?;
    Ok(())
}
