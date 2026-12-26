//! The old server's two SQLite files. They are only read, and checked at the end to be unchanged.
use crate::tables::{File, Kind, Table};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    io::Read,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use ting_client::endpoints::ACCOUNTS_BACKEND;

/// The tables of Ting 0.4 with their columns. `?` marks what older versions did not have yet: the
/// old server adds it when it starts, and so does this program, without writing to the file.
const MAIN: &[(&str, &str)] = &[
    ("types", "ctx app name description"),
    ("grants", "id ctx app recipient active"),
    ("preferences", "ctx recipient app scope enabled"),
    (
        "tings",
        "id ctx app recipient type created body silent read",
    ),
    ("keys", "ctx owner kind key fingerprint response expires"),
    ("hooks", "id ctx recipient state receiver session"),
    (
        "deliveries",
        "hook message offered offer_receiver delivery read last_offer digest?",
    ),
    ("cursors", "id binding position boundary expires"),
    ("login_attempts", "id next expires"),
    ("type_namespaces?", "ctx prefix owner_app"),
    ("type_schemas?", "ctx name schema"),
    ("ting_preferences?", "ctx recipient app scope mode"),
    ("silent_state?", "message sent"),
    (
        "silent_schedules?",
        "ctx recipient enabled time timezone next_at default_pending?",
    ),
    ("receiver_sessions?", "id created"),
    ("receiver_accounts?", "receiver ctx recipient auth_session"),
    ("session_deliveries?", "receiver message batch"),
];
const AUTH: &[(&str, &str)] = &[
    (
        "account_sessions",
        "id payload revoked revoke_pending accounts?",
    ),
    ("account_logins", "id credential_hash response session"),
    ("account_exchanges", "id credential_hash"),
];
/// Sign-ins from before Silicon Accounts. The old server left them in the file under these names.
const OLD_AUTH: &[&str] = &[
    "sessions",
    "logins",
    "invalidated_logins",
    "testing_contexts",
    "catalog_authorizations",
    "catalog_grants",
];

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Value {
    Null,
    Text(String),
    Int(i64),
    Flag(bool),
    Bytes(Vec<u8>),
    Time(DateTime<Utc>),
}
pub struct Row {
    pub values: Vec<Value>,
    pub note: Option<String>,
    part: usize,
    number: i64,
}
impl Row {
    /// Where the row comes from, without anything that is in it.
    pub fn place(&self, table: &Table) -> String {
        format!(
            "table {}, row {}",
            table.parts[self.part].origin, self.number
        )
    }
    pub fn size(&self) -> usize {
        let size = |value: &Value| match value {
            Value::Text(text) => text.len(),
            Value::Bytes(bytes) => bytes.len(),
            _ => 8,
        };
        self.values.iter().map(size).sum()
    }
}

struct Opened {
    path: PathBuf,
    db: Connection,
    bytes: u64,
    sha256: String,
}
pub struct Source {
    main: Opened,
    auth: Opened,
    /// Tables from before Silicon Accounts.
    pub legacy: Vec<(File, String)>,
    /// What the files do not have, in words.
    pub notes: Vec<String>,
}

impl Source {
    pub fn open(from: &Path) -> Result<Self> {
        let mut auth = from.as_os_str().to_owned();
        auth.push(".auth");
        let mut source = Self {
            main: Opened::new(from)?,
            auth: Opened::new(Path::new(&auth))?,
            legacy: vec![],
            notes: vec![],
        };
        source.look(File::Main, MAIN)?;
        source.look(File::Auth, AUTH)?;
        let disputed: i64 = source.number(File::Main, &crate::tables::disputed(&source))?;
        ensure!(
            disputed == 0,
            "table type_namespaces: {disputed} type prefixes have two owners in types, tings and type_namespaces. The old server would not start with this file either"
        );
        Ok(source)
    }
    /// Compares the tables and columns with those this program knows, so that nothing is overlooked.
    fn look(&mut self, file: File, known: &[(&'static str, &'static str)]) -> Result<()> {
        let db = &self.opened(file).db;
        let mut found: Vec<String> = db
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut notes = vec![];
        for &(table, columns) in known {
            let (table, optional) = optional(table);
            let Some(at) = found.iter().position(|name| name == table) else {
                ensure!(
                    optional,
                    "{} is not a file of Ting 0.4: it has no table {table}",
                    self.opened(file).path.display()
                );
                // Queries find an empty table instead. It exists in memory only.
                let names: Vec<_> = columns.split(' ').map(optional_name).collect();
                db.execute_batch(&format!("CREATE TEMP TABLE {table}({})", names.join(",")))?;
                notes.push(format!("no table {table}: taken as empty"));
                continue;
            };
            found.remove(at);
            let mut has = columns_of(db, table)?;
            ensure!(
                !(table == "tings" && has.iter().any(|name| name == "org")),
                "The file is from before Silicon Accounts. Start Ting 0.4 once with a copy of it and move that copy"
            );
            for column in columns.split(' ') {
                let (column, optional) = self::optional(column);
                match has.iter().position(|name| name == column) {
                    Some(at) => drop(has.remove(at)),
                    None if optional => notes.push(format!(
                        "no column {table}.{column}: {} for every row, as the old server does",
                        filled_in(column)
                    )),
                    None => bail!("table {table} has no column {column}"),
                }
            }
            ensure!(
                has.is_empty(),
                "table {table} has a column this program does not know: {}",
                has.join(", ")
            );
        }
        let mut legacy = vec![];
        for name in found {
            let old = match file {
                File::Main => name.starts_with("legacy_"),
                File::Auth => OLD_AUTH.contains(&name.as_str()),
            };
            ensure!(
                old,
                "{} has a table this program does not know: {name}",
                self.opened(file).path.display()
            );
            legacy.push((file, name));
        }
        self.legacy.extend(legacy);
        self.notes.extend(notes);
        Ok(())
    }
    fn opened(&self, file: File) -> &Opened {
        match file {
            File::Main => &self.main,
            File::Auth => &self.auth,
        }
    }
    /// Whether the main file has this table from before Accounts.
    pub fn has(&self, legacy: &str) -> bool {
        let wanted = |(file, name): &(File, String)| *file == File::Main && name == legacy;
        self.legacy.iter().any(wanted)
    }
    /// The column's name, or what the old server fills in if the file does not have it.
    pub fn column(&self, table: &str, column: &'static str) -> String {
        let missing = format!("no column {table}.{column}:");
        if !self.notes.iter().any(|note| note.starts_with(&missing)) {
            return column.into();
        }
        format!("'{}'", filled_in(column)).replace("'0'", "0")
    }
    pub fn number(&self, file: File, sql: &str) -> Result<i64> {
        Ok(self.opened(file).db.query_row(sql, [], |row| row.get(0))?)
    }
    /// Size and SHA-256 of both files, for the summary.
    pub fn files(&self) -> [(&'static str, u64, &str); 2] {
        [
            ("ting.sqlite", &self.main),
            ("ting.sqlite.auth", &self.auth),
        ]
        .map(|(name, file)| (name, file.bytes, file.sha256.as_str()))
    }
    pub fn ensure_unchanged(&self) -> Result<()> {
        for opened in [&self.main, &self.auth] {
            ensure!(
                opened.sha256 == hash(&opened.path)?.1 && beside(&opened.path)?.is_none(),
                "{} changed while it was read. Use a copy that nothing writes to",
                opened.path.display()
            );
        }
        Ok(())
    }

    /// Hands every row that Postgres should have to `then`, in key order and one at a time.
    pub async fn each_row(
        &self,
        table: &Table,
        mut then: impl AsyncFnMut(Row) -> Result<()>,
    ) -> Result<()> {
        for (part, from) in table.parts.iter().enumerate() {
            let read = || format!("table {} cannot be read", from.origin);
            let db = &self.opened(from.file).db;
            let mut statement = db.prepare(&from.sql).with_context(read)?;
            let names: Vec<String> = statement
                .column_names()
                .iter()
                .map(|n| n.to_string())
                .collect();
            let mut rows = statement.query([]).with_context(read)?;
            let mut newest: Option<Row> = None;
            while let Some(raw) = rows.next().with_context(read)? {
                let row = match &from.json {
                    Some(label) => {
                        let number = raw.get(0)?;
                        Row {
                            values: vec![
                                Value::Text(label.clone()),
                                Value::Int(number),
                                Value::Text(json(&names[1..], raw)?),
                            ],
                            note: None,
                            part,
                            number,
                        }
                    }
                    None => typed(table, part, raw)?,
                };
                if table.name != "recipients" {
                    then(row).await?;
                    continue;
                }
                match &mut newest {
                    Some(held) if held.values[..2] == row.values[..2] => {
                        if row.values[2] > held.values[2] {
                            *held = row;
                        }
                    }
                    _ => {
                        if let Some(done) = newest.replace(row) {
                            then(done).await?;
                        }
                    }
                }
            }
            if let Some(last) = newest {
                then(last).await?;
            }
        }
        Ok(())
    }
}

fn optional(name: &'static str) -> (&'static str, bool) {
    name.strip_suffix('?')
        .map_or((name, false), |name| (name, true))
}
fn filled_in(column: &str) -> &'static str {
    match column {
        "accounts" => ACCOUNTS_BACKEND.default,
        _ => "0",
    }
}
fn optional_name(name: &'static str) -> &'static str {
    optional(name).0
}
fn columns_of(db: &Connection, table: &str) -> Result<Vec<String>> {
    Ok(db
        .prepare("SELECT name FROM pragma_table_xinfo(?)")?
        .query_map([table], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

impl Opened {
    fn new(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .with_context(|| format!("{} cannot be opened", path.display()))?;
        if let Some(extra) = beside(&path)? {
            bail!(
                "{} holds changes that are not in {} yet, or a server is still using it. Make a copy with SQLite's own .backup command and move that copy",
                extra.display(),
                path.display()
            );
        }
        let (bytes, sha256) = hash(&path)?;
        // `immutable`: no lock, no file next to it, and it works in a read-only folder.
        let mut uri = "file:".to_owned();
        for byte in path.as_os_str().as_bytes() {
            match byte {
                b'/' | b'.' | b'-' | b'_' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => {
                    uri.push(*byte as char)
                }
                _ => write!(uri, "%{byte:02X}")?,
            }
        }
        uri.push_str("?immutable=1");
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let check = |db: &Connection| -> rusqlite::Result<String> {
            db.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))
        };
        let db = Connection::open_with_flags(uri, flags)
            .with_context(|| format!("{} cannot be opened", path.display()))?;
        let state =
            check(&db).with_context(|| format!("{} is not a whole SQLite file", path.display()))?;
        ensure!(
            state == "ok",
            "{} is damaged; SQLite says: {state}",
            path.display()
        );
        Ok(Self {
            path,
            db,
            bytes,
            sha256,
        })
    }
}
/// A file next to the database with changes that SQLite has not put into it yet.
fn beside(path: &Path) -> Result<Option<PathBuf>> {
    for end in ["-wal", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(end);
        match std::fs::metadata(&name) {
            Ok(file) if file.len() > 0 => return Ok(Some(name.into())),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("cannot look next to the file"),
        }
    }
    Ok(None)
}
fn hash(path: &Path) -> Result<(u64, String)> {
    let read = || format!("{} cannot be read", path.display());
    let mut file = std::fs::File::open(path).with_context(read)?;
    let (mut sha, mut bytes, mut buffer) = (Sha256::new(), 0, vec![0; 1 << 20]);
    loop {
        let read = file.read(&mut buffer).with_context(read)?;
        if read == 0 {
            return Ok((bytes, hex::encode(sha.finalize())));
        }
        sha.update(&buffer[..read]);
        bytes += read as u64;
    }
}

/// One old row as Postgres shall have it, or an error that names the row and not its content.
fn typed(table: &Table, part: usize, raw: &rusqlite::Row) -> Result<Row> {
    let count = table.columns.len();
    let mut row = Row {
        values: Vec::with_capacity(count),
        note: raw.get(count + 1)?,
        part,
        number: raw.get(count)?,
    };
    for (index, column) in table.columns.iter().enumerate() {
        match value(column.kind, column.null, raw.get_ref(index)?) {
            Ok(value) => row.values.push(value),
            Err(why) => bail!("{}: {} {why}", row.place(table), column.name),
        }
    }
    if table.name == "tings" {
        let [Value::Text(created), Value::Text(body)] = &row.values[5..7] else {
            unreachable!("created and body are texts")
        };
        let time =
            time(created).map_err(|why| anyhow::anyhow!("{}: created {why}", row.place(table)))?;
        if time.to_rfc3339_opts(SecondsFormat::Micros, true) != *created {
            row.note = Some("created is written in another way, kept as it is".into());
        }
        let session =
            session_id(body).map_err(|why| anyhow::anyhow!("{}: {why}", row.place(table)))?;
        row.values[9] = session;
    }
    Ok(row)
}
fn value(kind: Kind, null: bool, raw: ValueRef) -> Result<Value, &'static str> {
    Ok(match (kind, raw) {
        (_, ValueRef::Null) if null => Value::Null,
        (_, ValueRef::Null) => return Err("is NULL, and Postgres needs a value there"),
        (Kind::Text, ValueRef::Text(text)) => Value::Text(utf8(text)?.into()),
        (Kind::Flag, ValueRef::Integer(number @ 0..=1)) => Value::Flag(number == 1),
        (Kind::Flag, ValueRef::Integer(_)) => return Err("is neither 0 nor 1"),
        (Kind::Int, ValueRef::Integer(number)) => Value::Int(number),
        (Kind::Bytes, ValueRef::Blob(bytes)) => Value::Bytes(bytes.into()),
        (Kind::Time, ValueRef::Text(text)) => Value::Time(time(utf8(text)?)?),
        _ => return Err("has a value of the wrong type"),
    })
}
fn utf8(text: &[u8]) -> Result<&str, &'static str> {
    let text = std::str::from_utf8(text).map_err(|_| "is not valid UTF-8")?;
    match text.contains('\0') {
        true => Err("has a NUL character, which Postgres cannot store"),
        false => Ok(text),
    }
}
/// Postgres counts microseconds, and so do new tings: each is at least one later than the last.
fn time(text: &str) -> Result<DateTime<Utc>, &'static str> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .and_then(|time| DateTime::from_timestamp_micros(time.timestamp_micros()))
        .ok_or("is not a time in RFC 3339 format")
}
fn session_id(body: &str) -> Result<Value, &'static str> {
    // serde refuses a second `session_id` here; other fields are only checked to be JSON.
    #[derive(serde::Deserialize)]
    struct Body {
        session_id: Option<serde_json::Value>,
    }
    if !body.trim_start().starts_with('{') {
        return Err("body is not a JSON object");
    }
    let body: Body = serde_json::from_str(body).map_err(|_| "body is not a JSON object")?;
    match body.session_id {
        None => Ok(Value::Null),
        Some(serde_json::Value::String(id)) if !id.contains('\0') => Ok(Value::Text(id)),
        Some(_) => Err("body.session_id is not a text that Postgres can store"),
    }
}
/// A whole old row as JSON, columns in their old order. Bytes become {"base64":"..."}; the two other
/// things JSON cannot say are marked in the same way.
fn json(names: &[String], raw: &rusqlite::Row) -> Result<String> {
    let mut out = "{".to_owned();
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write!(out, "{}:", serde_json::to_string(name)?)?;
        match raw.get_ref(index + 1)? {
            ValueRef::Null => out.push_str("null"),
            ValueRef::Integer(number) => write!(out, "{number}")?,
            ValueRef::Real(number) if number.is_finite() => {
                out.push_str(&serde_json::to_string(&number)?)
            }
            ValueRef::Real(number) => write!(out, "{{\"real\":\"{number}\"}}")?,
            ValueRef::Text(text) => match std::str::from_utf8(text) {
                Ok(text) => out.push_str(&serde_json::to_string(text)?),
                Err(_) => write!(out, "{{\"text_base64\":\"{}\"}}", STANDARD.encode(text))?,
            },
            ValueRef::Blob(bytes) => write!(out, "{{\"base64\":\"{}\"}}", STANDARD.encode(bytes))?,
        }
    }
    out.push('}');
    Ok(out)
}
