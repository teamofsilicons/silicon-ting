//! Copies a Ting server's two SQLite files into Postgres and proves that nothing is missing.
//! `source` reads the old files, `tables` says what goes where, `target` writes and compares.
mod source;
mod tables;
mod target;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use source::Source;
use sqlx::{Connection, PgConnection};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};
use target::Sum;

#[tokio::main]
async fn main() -> ExitCode {
    let arguments = clap::Command::new("ting-move-data")
        .version(env!("CARGO_PKG_VERSION"))
        .about(
            "Copies a Ting server's SQLite files into Postgres and proves that nothing is missing",
        )
        .after_help(
            "DATABASE_URL names the Postgres database. Run `ting-server migrate` on it first.",
        )
        .arg(
            clap::Arg::new("from")
                .long("from")
                .value_name("FILE")
                .required(true)
                .value_parser(clap::value_parser!(PathBuf))
                .help("A copy of ting.sqlite, with ting.sqlite.auth next to it"),
        )
        .arg(
            clap::Arg::new("practice")
                .long("practice")
                .action(clap::ArgAction::SetTrue)
                .help("Servers on this database send nothing to anybody. For trying out a copy of real data"),
        )
        .get_matches();
    let from = arguments.get_one::<PathBuf>("from").expect("required");
    match run(from, arguments.get_flag("practice")).await {
        Ok(summary) => {
            print!("{summary}");
            ExitCode::SUCCESS
        }
        // Not {:?}: Postgres's own details can hold content.
        Err(error) => {
            eprintln!("ting-move-data stopped: {error:#}.");
            ExitCode::FAILURE
        }
    }
}

async fn run(from: &Path, practice: bool) -> Result<String> {
    let started = Instant::now();
    let source = Source::open(from).map_err(unchanged)?;
    let url = std::env::var("DATABASE_URL").context("DATABASE_URL is not set")?;
    let mut pg = PgConnection::connect(&url)
        .await
        .context("Postgres does not answer")
        .map_err(unchanged)?;
    let mut transaction = pg.begin().await?;
    let done = match move_all(&mut transaction, &source, practice).await {
        Ok(done) => done,
        Err(error) => {
            // If this fails too, the connection is gone, and Postgres takes everything back itself.
            transaction.rollback().await.ok();
            return Err(unchanged(error));
        }
    };
    transaction.commit().await.context(
        "Postgres did not confirm the end of the move. Start it again; it finds out what is there",
    )?;
    Ok(done.text(started))
}

fn unchanged(error: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{error:#}. Nothing was changed")
}

struct Done {
    practice: bool,
    sums: Vec<(&'static str, Sum)>,
    /// What is not an exact copy, and how many rows that concerns.
    changes: BTreeMap<String, i64>,
    notes: Vec<String>,
}
async fn move_all(pg: &mut PgConnection, source: &Source, practice: bool) -> Result<Done> {
    let tables = tables::all(source);
    target::prepare(pg, &tables).await?;
    let last = target::last_move(pg).await?;
    for table in &tables {
        target::refuse_other_rows(pg, source, table, last.as_ref()).await?;
    }
    target::empty(pg, &tables).await?;

    let mut changes = BTreeMap::new();
    for table in &tables {
        let copied = target::copy(pg, source, table, &mut changes).await?;
        // Counted in another way than copied, so that a mistake in a query cannot hide rows.
        let mut expected = 0;
        for (file, sql) in &table.count {
            expected += source.number(*file, sql)?;
        }
        for (why, sql) in &table.left_out {
            let rows = source.number(table.parts[0].file, sql)?;
            expected -= rows;
            if rows > 0 {
                changes.insert(format!("{}: {why}", table.name), rows);
            }
        }
        ensure!(
            copied == expected,
            "table {}: {copied} old rows were read, but there are {expected}",
            table.name
        );
        eprintln!("copied {} ({copied} old rows)", table.name);
    }
    for table in [
        "receiver_sessions",
        "receiver_accounts",
        "session_deliveries",
    ] {
        let rows = source.number(tables::File::Main, &format!("SELECT count(*) FROM {table}"))?;
        if rows > 0 {
            changes.insert(format!("{table}: {}", tables::DEAD_SESSION), rows);
        }
    }

    let mut sums = vec![];
    for table in &tables {
        sums.push((table.name, target::compare(pg, source, table, false).await?));
        eprintln!("compared {}", table.name);
    }
    source.ensure_unchanged()?;
    let files: BTreeMap<_, _> = source
        .files()
        .map(|(name, bytes, sha256)| (name, json!({"bytes": bytes, "sha256": sha256})))
        .into();
    let summary = json!({
        "version": env!("CARGO_PKG_VERSION"),
        // The server reads this when it starts.
        "practice": practice,
        "files": files,
        "tables": sums.iter().map(|(name, sum)| (*name, json!(sum))).collect::<BTreeMap<_, _>>(),
        "changes": changes,
        "notes": source.notes,
    });
    target::write_down(pg, &summary.to_string()).await?;
    target::analyze(pg, &tables).await?;
    Ok(Done {
        practice,
        sums,
        changes,
        notes: source.notes.clone(),
    })
}

impl Done {
    fn text(&self, started: Instant) -> String {
        let mut out = "Everything is in Postgres and equal to the old files.\n\n".to_owned();
        for (name, sum) in &self.sums {
            let _ = writeln!(out, "{name:<18}{:>10}  {}", sum.rows, sum.sha256);
        }
        if !self.changes.is_empty() {
            out.push_str("\nNot copied one to one (rows):\n");
        }
        for (what, rows) in &self.changes {
            let _ = writeln!(out, "{rows:>10}  {what}");
        }
        if !self.notes.is_empty() {
            out.push_str("\nThe old files are from an older version:\n");
        }
        for note in &self.notes {
            let _ = writeln!(out, "  {note}");
        }
        out.push_str(match self.practice {
            true => "\nThis is a practice copy: a server on it sends nothing.\n",
            false => "\nThis is the real copy: a server on it sends everything that waits.\n",
        });
        let _ = writeln!(out, "\n{:.1} seconds", started.elapsed().as_secs_f64());
        out
    }
}
