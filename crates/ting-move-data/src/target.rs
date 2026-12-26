//! The new server's Postgres database. Everything here happens in one transaction.
use crate::{
    source::{Row, Source, Value},
    tables::{Kind, Table},
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Executor, PgConnection, Row as _, postgres::PgRow};
use std::{cmp::Ordering, collections::BTreeMap};

/// Only one move at a time: "Tingmove" as a number.
const LOCK: i64 = i64::from_be_bytes(*b"Tingmove");
/// Written by running servers only. Rows in them mean that somebody uses the new server.
const LIVE: [&str; 4] = [
    "receiver_sessions",
    "receiver_accounts",
    "session_deliveries",
    "receiver_events",
];

impl Kind {
    fn postgres(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Flag => "boolean",
            Self::Int => "bigint",
            Self::Bytes => "bytea",
            Self::Time => "timestamp with time zone",
        }
    }
}

/// How many rows a table has, and a SHA-256 over all of them in key order.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sum {
    pub rows: u64,
    pub sha256: String,
}
/// Each value goes in as one letter for its type, its length and its bytes, so that no two different
/// rows look the same.
struct Adding {
    sha: Sha256,
    rows: u64,
}
impl Adding {
    fn new(table: &Table) -> Self {
        let mut sum = Self {
            sha: Sha256::new(),
            rows: 0,
        };
        sum.bytes(b'T', table.name.as_bytes());
        for column in &table.columns {
            sum.bytes(b'C', column.name.as_bytes());
        }
        sum
    }
    fn bytes(&mut self, kind: u8, bytes: &[u8]) {
        self.sha.update([kind]);
        self.sha.update((bytes.len() as u64).to_be_bytes());
        self.sha.update(bytes);
    }
    fn row(&mut self, values: &[Value]) {
        self.rows += 1;
        for value in values {
            match value {
                Value::Null => self.bytes(b'n', &[]),
                Value::Text(text) => self.bytes(b't', text.as_bytes()),
                Value::Int(number) => self.bytes(b'i', &number.to_be_bytes()),
                Value::Flag(flag) => self.bytes(b'f', &[*flag as u8]),
                Value::Bytes(bytes) => self.bytes(b'b', bytes),
                Value::Time(time) => self.bytes(b'm', &time.timestamp_micros().to_be_bytes()),
            }
        }
    }
    fn done(self) -> Sum {
        Sum {
            rows: self.rows,
            sha256: hex::encode(self.sha.finalize()),
        }
    }
}

/// Everything that must be true before the first change. Locks all tables until the end.
pub async fn prepare(pg: &mut PgConnection, tables: &[Table]) -> Result<()> {
    pg.execute("SET LOCAL statement_timeout=0; SET LOCAL idle_in_transaction_session_timeout=0; SET LOCAL lock_timeout='15s'; SET LOCAL synchronous_commit=on")
        .await?;
    let alone: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(LOCK)
        .fetch_one(&mut *pg)
        .await?;
    ensure!(alone, "Another ting-move-data is working on this database");
    check_schema(pg, tables).await?;
    // Asked twice, because a server could start in between. After the lock none can.
    refuse_running_server(pg).await?;
    let all: Vec<_> = tables.iter().map(|table| table.name).chain(LIVE).collect();
    let lock = format!(
        "LOCK TABLE copies,data_moves,{} IN ACCESS EXCLUSIVE MODE",
        all.join(",")
    );
    pg.execute(AssertSqlSafe(lock))
        .await
        .context("Ting's tables are in use, so they cannot be locked")?;
    refuse_running_server(pg).await?;
    for table in LIVE {
        ensure!(
            !has_rows(pg, table).await?,
            "Table {table} in Postgres has rows, so the new server was already used. Use an empty database"
        );
    }
    Ok(())
}
async fn refuse_running_server(pg: &mut PgConnection) -> Result<()> {
    let running: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM copies WHERE seen > clock_timestamp() - interval '60 seconds'",
    )
    .fetch_one(pg)
    .await?;
    ensure!(
        running == 0,
        "{running} copies of ting-server use this database, or did in the last minute. Stop them, wait a minute and start again"
    );
    Ok(())
}
async fn has_rows(pg: &mut PgConnection, table: &str) -> Result<bool> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM {table})");
    Ok(sqlx::query_scalar(AssertSqlSafe(sql)).fetch_one(pg).await?)
}
async fn check_schema(pg: &mut PgConnection, tables: &[Table]) -> Result<()> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text, data_type::text FROM information_schema.columns WHERE table_schema=current_schema()",
    )
    .fetch_all(pg)
    .await?;
    let mut found = BTreeMap::<String, BTreeMap<String, String>>::new();
    for (table, column, kind) in rows {
        found.entry(table).or_default().insert(column, kind);
    }
    let missing = tables.iter().map(|table| table.name).chain(LIVE);
    let missing: Vec<_> = missing
        .chain(["copies", "data_moves"])
        .filter(|name| !found.contains_key(*name))
        .collect();
    ensure!(
        missing.is_empty(),
        "The database is not prepared: it has no table {}. Run `ting-server migrate` first",
        missing.join(", ")
    );
    for table in tables {
        let expected: BTreeMap<_, _> = table
            .columns
            .iter()
            .map(|column| (column.name.to_owned(), column.kind.postgres().to_owned()))
            .collect();
        ensure!(
            found[table.name] == expected,
            "Table {} in Postgres has other columns than this program expects. Use ting-server and ting-move-data of the same version",
            table.name
        );
    }
    Ok(())
}

/// The sums that the last finished move wrote down.
pub async fn last_move(pg: &mut PgConnection) -> Result<Option<BTreeMap<String, Sum>>> {
    #[derive(serde::Deserialize)]
    struct Summary {
        tables: BTreeMap<String, Sum>,
    }
    let summary: Option<String> =
        sqlx::query_scalar("SELECT summary FROM data_moves ORDER BY id DESC LIMIT 1")
            .fetch_optional(pg)
            .await?;
    summary
        .map(|text| serde_json::from_str::<Summary>(&text).map(|summary| summary.tables))
        .transpose()
        .context("The last row of data_moves cannot be read")
}
/// Stops if the table has anything that would get lost by filling it again.
pub async fn refuse_other_rows(
    pg: &mut PgConnection,
    source: &Source,
    table: &Table,
    last: Option<&BTreeMap<String, Sum>>,
) -> Result<()> {
    match last {
        Some(last) => ensure!(
            last.get(table.name) == Some(&sum(pg, table).await?),
            "Table {} in Postgres changed since the last move, so the new server was already used. Use an empty database",
            table.name
        ),
        None if has_rows(pg, table.name).await? => {
            compare(pg, source, table, true).await.with_context(|| {
                format!(
                    "Postgres already has other data than the old files. Use an empty database{}",
                    match table.name {
                        "type_namespaces" =>
                            ", and set TING_TYPE_PREFIX_ALIASES as on the old server",
                        _ => "",
                    }
                )
            })?;
        }
        None => {}
    }
    Ok(())
}
pub async fn empty(pg: &mut PgConnection, tables: &[Table]) -> Result<()> {
    let names: Vec<_> = tables.iter().map(|table| table.name).collect();
    // session_deliveries is empty, but Postgres wants it named because it points to tings.
    let sql = format!("TRUNCATE {},session_deliveries", names.join(","));
    pg.execute(AssertSqlSafe(sql)).await?;
    Ok(())
}

/// Copies all rows of one table. Returns how many old rows that were, and counts the notes.
pub async fn copy(
    pg: &mut PgConnection,
    source: &Source,
    table: &Table,
    notes: &mut BTreeMap<String, i64>,
) -> Result<i64> {
    let (mut batch, mut size, mut old_rows) = (vec![], 0, 0);
    source
        .each_row(table, async |row| {
            let added = row
                .note
                .as_ref()
                .is_some_and(|note| note.starts_with("added"));
            old_rows += i64::from(!added);
            if let Some(note) = &row.note {
                *notes.entry(format!("{}: {note}", table.name)).or_default() += 1;
            }
            size += row.size();
            batch.push(row);
            if batch.len() == 1000 || size > 4 << 20 {
                insert(pg, table, &batch).await?;
                batch.clear();
                size = 0;
            }
            Ok(())
        })
        .await?;
    insert(pg, table, &batch).await?;
    Ok(old_rows)
}
async fn insert(pg: &mut PgConnection, table: &Table, rows: &[Row]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    pg.execute("SAVEPOINT batch").await?;
    if let Err(error) = insert_together(pg, table, rows).await {
        // Which row was it? If the connection is gone, the first error says more.
        if pg.execute("ROLLBACK TO SAVEPOINT batch").await.is_err() {
            return Err(error).with_context(|| format!("table {}", table.name));
        }
        for row in rows {
            insert_together(pg, table, std::slice::from_ref(row))
                .await
                .with_context(|| format!("{}: Postgres refuses it", row.place(table)))?;
        }
    }
    pg.execute("RELEASE SAVEPOINT batch").await?;
    Ok(())
}
async fn insert_together(pg: &mut PgConnection, table: &Table, rows: &[Row]) -> sqlx::Result<()> {
    let names: Vec<_> = table.columns.iter().map(|column| column.name).collect();
    let values: Vec<_> = (1..)
        .zip(&table.columns)
        .map(|(number, column)| format!("${number}::{}[]", column.kind.postgres()))
        .collect();
    let mut query = sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO {}({}) SELECT * FROM unnest({})",
        table.name,
        names.join(","),
        values.join(",")
    )));
    for (index, column) in table.columns.iter().enumerate() {
        macro_rules! bind {
            ($kind:path, $value:ident => $as:expr) => {
                query.bind(
                    rows.iter()
                        .map(|row| match &row.values[index] {
                            $kind($value) => Some($as),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                )
            };
        }
        query = match column.kind {
            Kind::Text => bind!(Value::Text, text => text.as_str()),
            Kind::Flag => bind!(Value::Flag, flag => *flag),
            Kind::Int => bind!(Value::Int, number => *number),
            Kind::Bytes => bind!(Value::Bytes, bytes => bytes.as_slice()),
            Kind::Time => bind!(Value::Time, time => *time),
        };
    }
    query.execute(pg).await?;
    Ok(())
}

fn select(table: &Table) -> String {
    let names: Vec<_> = table.columns.iter().map(|column| column.name).collect();
    let key: Vec<_> = table.columns[..table.key]
        .iter()
        .map(|column| match column.kind {
            Kind::Text => format!("{} COLLATE \"C\"", column.name),
            _ => column.name.into(),
        })
        .collect();
    format!(
        "SELECT {} FROM {} ORDER BY {}",
        names.join(","),
        table.name,
        key.join(",")
    )
}
fn values(table: &Table, row: &PgRow) -> Result<Vec<Value>> {
    let value = |(index, kind): (usize, Kind)| -> sqlx::Result<Value> {
        Ok(match kind {
            Kind::Text => row.try_get::<Option<_>, _>(index)?.map(Value::Text),
            Kind::Flag => row.try_get::<Option<_>, _>(index)?.map(Value::Flag),
            Kind::Int => row.try_get::<Option<_>, _>(index)?.map(Value::Int),
            Kind::Bytes => row.try_get::<Option<_>, _>(index)?.map(Value::Bytes),
            Kind::Time => row
                .try_get::<Option<DateTime<Utc>>, _>(index)?
                .map(Value::Time),
        }
        .unwrap_or(Value::Null))
    };
    let kinds = table.columns.iter().map(|column| column.kind);
    let values: sqlx::Result<Vec<Value>> = kinds.enumerate().map(value).collect();
    values.with_context(|| format!("table {} in Postgres cannot be read", table.name))
}
async fn sum(pg: &mut PgConnection, table: &Table) -> Result<Sum> {
    let mut rows = sqlx::query(AssertSqlSafe(select(table))).fetch(pg);
    let mut sum = Adding::new(table);
    while let Some(row) = rows.try_next().await? {
        sum.row(&values(table, &row)?);
    }
    Ok(sum.done())
}
/// Reads the old file again and Postgres next to it, row by row, and stops at the first difference.
/// With `partly`, Postgres may still miss rows.
pub async fn compare(
    pg: &mut PgConnection,
    source: &Source,
    table: &Table,
    partly: bool,
) -> Result<Sum> {
    let mut rows = sqlx::query(AssertSqlSafe(select(table))).fetch(pg);
    let (mut old, mut new) = (Adding::new(table), Adding::new(table));
    let one = |row: Option<PgRow>| row.map(|row| values(table, &row)).transpose();
    let mut next = one(rows.try_next().await?)?;
    source
        .each_row(table, async |row| {
            old.row(&row.values);
            let key = ..table.key;
            let order = next.as_ref().map(|found| found[key].cmp(&row.values[key]));
            match (order, &next) {
                (Some(Ordering::Equal), Some(found)) => {
                    let mut columns = table.columns.iter().enumerate();
                    if let Some((_, column)) = columns.find(|(i, _)| found[*i] != row.values[*i]) {
                        bail!(
                            "{}: {} is different in Postgres",
                            row.place(table),
                            column.name
                        );
                    }
                    new.row(found);
                    next = one(rows.try_next().await?)?;
                }
                (Some(Ordering::Less), _) => {
                    bail!(
                        "table {}: Postgres has a row that the old file does not have",
                        table.name
                    )
                }
                _ if partly => {}
                _ => bail!(
                    "{}: it is missing in table {} in Postgres",
                    row.place(table),
                    table.name
                ),
            }
            Ok(())
        })
        .await?;
    ensure!(
        next.is_none(),
        "table {}: Postgres has a row that the old file does not have",
        table.name
    );
    let (old, new) = (old.done(), new.done());
    ensure!(
        partly || old == new,
        "table {}: the checksums differ",
        table.name
    );
    Ok(new)
}
/// So that Postgres plans well from the first request on.
pub async fn analyze(pg: &mut PgConnection, tables: &[Table]) -> Result<()> {
    let names: Vec<_> = tables.iter().map(|table| table.name).collect();
    pg.execute(AssertSqlSafe(format!("ANALYZE {}", names.join(","))))
        .await?;
    Ok(())
}
pub async fn write_down(pg: &mut PgConnection, summary: &str) -> Result<()> {
    sqlx::query("INSERT INTO data_moves(finished,summary) VALUES(clock_timestamp(),$1)")
        .bind(summary)
        .execute(pg)
        .await?;
    Ok(())
}
