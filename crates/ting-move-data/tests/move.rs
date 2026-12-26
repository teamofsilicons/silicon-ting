//! Runs the real program on old databases with made-up data and looks into Postgres afterwards.
//! Needs TING_TEST_DATABASE_URL: `bash deploy/pods/with-postgres.sh cargo test -p silicon-ting-move-data`.
use chrono::{DateTime, Utc};
use rusqlite::{Connection as Sqlite, OpenFlags, params};
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

const STORE: &str = include_str!("old/store.sql");
const AUTH: &str = include_str!("old/auth.sql");
const RESTART: &str = include_str!("old/restart.sql");
const FIRST_STORE: &str = include_str!("old/first-store.sql");
const FIRST_AUTH: &str = include_str!("old/first-auth.sql");
const BEFORE_ACCOUNTS: &str = include_str!("old/before-accounts.sql");
const BEFORE_ACCOUNTS_AUTH: &str = include_str!("old/before-accounts-auth.sql");
const SCHEMA: &str = include_str!("../../ting-server/migrations/0001_ting.sql");
/// In every made-up text, so that a test sees when the program prints content.
const CONTENT: &str = "Grüße 🎉 中文";

/// Every table with its key and columns. `:f` is a yes or no, `:b` are bytes.
const TABLES: &[(&str, usize, &str)] = &[
    ("types", 2, "ctx name app description"),
    ("type_schemas", 2, "ctx name schema"),
    ("type_namespaces", 2, "ctx prefix owner_app"),
    ("grants", 1, "id ctx app recipient active:f"), // off_by_recipient is checked below
    ("preferences", 4, "ctx recipient app scope enabled:f"),
    ("ting_preferences", 4, "ctx recipient app scope mode"),
    (
        "silent_schedules",
        2,
        "ctx recipient enabled:f time timezone next_at default_pending:f",
    ),
    (
        "tings",
        1,
        "id ctx app recipient type created body silent:f read:f",
    ),
    ("silent_state", 1, "message sent:f"),
    ("keys", 4, "ctx owner kind key fingerprint response expires"),
    ("hooks", 1, "id ctx recipient state receiver session"),
    (
        "deliveries",
        2,
        "hook message offered:f offer_receiver delivery:f read:f last_offer digest:f",
    ),
    ("cursors", 1, "id binding position boundary expires"),
    ("login_attempts", 1, "id next expires"),
    (
        "account_sessions",
        1,
        "id payload:b revoked:f revoke_pending:f accounts",
    ),
    ("account_logins", 1, "id credential_hash response:b session"),
    ("account_exchanges", 1, "id credential_hash"),
];
type Rows = Vec<Vec<Option<String>>>;

/// A folder with the two files of an old server.
struct Old(PathBuf);
impl Old {
    fn new(store: &str, auth: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("ting move % {}", uuid::Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let old = Self(folder);
        old.change(store);
        old.change_auth(auth);
        old
    }
    /// Made-up data with everything that a running 0.4.0 server writes.
    fn filled(tings: usize) -> Self {
        let old = Self::new(STORE, AUTH);
        fill(&old, tings);
        old
    }
    fn path(&self) -> PathBuf {
        self.0.join("ting.sqlite")
    }
    fn auth(&self) -> PathBuf {
        self.0.join("ting.sqlite.auth")
    }
    fn open(&self) -> Sqlite {
        let db = Sqlite::open(self.path()).unwrap();
        db.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
        db
    }
    fn change(&self, sql: &str) {
        self.open().execute_batch(sql).unwrap();
    }
    fn change_auth(&self, sql: &str) {
        let db = Sqlite::open(self.auth()).unwrap();
        db.execute_batch(sql).unwrap();
    }
    fn copy(&self) -> Self {
        let copy = std::env::temp_dir().join(format!("ting move % {}", uuid::Uuid::new_v4()));
        fs::create_dir(&copy).unwrap();
        for (name, bytes) in self.content() {
            fs::write(copy.join(name), bytes).unwrap();
        }
        Self(copy)
    }
    fn content(&self) -> BTreeMap<String, Vec<u8>> {
        let files = fs::read_dir(&self.0).unwrap().map(|file| {
            let file = file.unwrap();
            let name = file.file_name().into_string().unwrap();
            (name, fs::read(file.path()).unwrap())
        });
        files.collect()
    }
}
impl Drop for Old {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// An own database with the new server's schema.
struct New {
    url: String,
    name: String,
    pg: PgConnection,
}
impl New {
    async fn new() -> Self {
        let mut new = Self::without_schema().await;
        new.pg.execute(SCHEMA).await.unwrap();
        new
    }
    async fn without_schema() -> Self {
        let server = std::env::var("TING_TEST_DATABASE_URL")
            .expect("TING_TEST_DATABASE_URL names a Postgres for tests");
        let name = format!("ting_move_{}", uuid::Uuid::new_v4().simple());
        let mut admin = PgConnection::connect(&server).await.unwrap();
        admin
            .execute(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .await
            .unwrap();
        let url = format!("{}/{name}", server.rsplit_once('/').unwrap().0);
        let pg = PgConnection::connect(&url).await.unwrap();
        Self { url, name, pg }
    }
    async fn run(&mut self, sql: &str) {
        self.pg.execute(AssertSqlSafe(sql)).await.unwrap();
    }
    async fn number(&mut self, sql: &str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&mut self.pg)
            .await
            .unwrap()
    }
    async fn text(&mut self, sql: &str) -> Option<String> {
        sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&mut self.pg)
            .await
            .unwrap()
    }
    async fn rows(&mut self, table: &str) -> i64 {
        self.number(&format!("SELECT count(*) FROM {table}")).await
    }
    /// All tables as texts, to see whether anything changed.
    async fn everything(&mut self) -> BTreeMap<&'static str, Rows> {
        let mut all = BTreeMap::new();
        for (table, key, columns) in TABLES {
            all.insert(*table, self.dump(table, *key, columns).await);
        }
        all.insert(
            "recipients",
            self.dump("recipients", 2, "ctx recipient last_created")
                .await,
        );
        all.insert(
            "legacy_rows",
            self.dump("legacy_rows", 2, "source number value").await,
        );
        all.insert("data_moves", self.dump("data_moves", 1, "id summary").await);
        all
    }
    async fn dump(&mut self, table: &str, key: usize, columns: &str) -> Rows {
        let columns: Vec<_> = columns
            .split(' ')
            .map(|c| c.split_once(':').unwrap_or((c, "")))
            .collect();
        let values: Vec<_> = columns
            .iter()
            .map(|(name, kind)| match *kind {
                "f" => format!("{name}::int::text"),
                "b" => format!("upper(encode({name},'hex'))"),
                _ => format!("{name}::text"),
            })
            .collect();
        let key: Vec<_> = columns[..key].iter().map(|(name, _)| *name).collect();
        let sql = format!(
            "SELECT ARRAY[{}]::text[] FROM {table} ORDER BY {}",
            values.join(","),
            key.join(",")
        );
        sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_all(&mut self.pg)
            .await
            .unwrap()
    }
    async fn done(self) {
        self.pg.close().await.unwrap();
        let server = std::env::var("TING_TEST_DATABASE_URL").unwrap();
        let mut admin = PgConnection::connect(&server).await.unwrap();
        let sql = format!("DROP DATABASE {} WITH (FORCE)", self.name);
        admin.execute(AssertSqlSafe(sql)).await.unwrap();
    }
}

/// Runs the program. Gives everything it printed, `Err` if it did not end well.
fn start(from: &Path, url: &str) -> Result<String, String> {
    start_with(from, url, &[])
}
fn start_with(from: &Path, url: &str, flags: &[&str]) -> Result<String, String> {
    let output = Command::new(env!("CARGO_BIN_EXE_ting-move-data"))
        .args(flags)
        .arg("--from")
        .arg(from)
        .env("DATABASE_URL", url)
        .output()
        .unwrap();
    let text =
        String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap();
    for secret in ["Grüße", "🎉", "msg_", "-4000-8000-", "hash-of", "ting-test"] {
        assert!(!text.contains(secret), "the output has content: {text}");
    }
    match output.status.code() {
        Some(0) => Ok(text),
        _ => Err(text),
    }
}
/// The lines with counts and checksums only.
fn sums(text: &str) -> Vec<&str> {
    text.lines().filter(|line| line.len() == 94).collect()
}
fn person(number: usize) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}
/// In another order than the times, as real ids are.
fn message(number: usize) -> String {
    format!(
        "msg_{:032x}",
        (number as u128 + 1).wrapping_mul(0x9e3779b97f4a7c15f39cc0605cedc835)
    )
}
fn created(number: usize) -> String {
    let start: DateTime<Utc> = "2026-12-01T00:00:00Z".parse().unwrap();
    (start + chrono::Duration::microseconds(number as i64 * 1_234_567))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}
fn encrypted(number: usize) -> Vec<u8> {
    (0..600)
        .map(|i| ((i * 7 + number * 31) % 256) as u8)
        .collect()
}

fn fill(old: &Old, tings: usize) {
    let mut db = old.open();
    let tx = db.transaction().unwrap();
    tx.execute_batch(&format!(
        "INSERT INTO types VALUES('accounts','demo','demo.finished','{CONTENT}'),('accounts','demo','demo.build.finished',''),('accounts','silicon-cells','cells.failing','Failing');
         INSERT INTO type_namespaces VALUES('accounts','demo','demo'),('accounts','cells','silicon-cells'),('accounts','reserved','later');
         INSERT INTO type_schemas VALUES('accounts','demo.finished','{{\"type\":\"object\",\"title\":\"{CONTENT}\"}}'),('accounts','cells.failing','{{}}');
         INSERT INTO cursors VALUES('cur_1','accounts:x','[\"2026-12-01T00:00:00.000000Z\",\"a\"]','2026-12-01T00:00:00.000000Z',1800000000);
         INSERT INTO login_attempts VALUES('login_1','/preferences',1800000000);
         INSERT INTO receiver_sessions VALUES('receiver_1','2026-12-01T00:00:00.000000Z');
         INSERT INTO grants VALUES('sub_session','accounts','demo','session:receiver_1',1);
         INSERT INTO silent_schedules VALUES('accounts','session:receiver_1',1,'09:00','UTC',1800000000,1);
         INSERT INTO ting_preferences VALUES('accounts','session:receiver_1','demo','app','silent');"
    ))
    .unwrap();
    for i in 0..20 {
        let p = person(i);
        let state = ["connected", "disconnected", "paused", "detached"][i % 4];
        let live = (i % 4 == 0).then_some("receiver_1");
        tx.execute(
            "INSERT INTO grants VALUES(?,'accounts',?,?,?)",
            params![format!("sub_{i}"), "demo", p, i % 5 != 0],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO hooks VALUES(?,'accounts',?,?,?,?)",
            params![
                format!("hook_{i:02}"),
                p,
                state,
                live,
                live.map(|_| "hash-of-token")
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO silent_schedules VALUES('accounts',?,?,'18:45','Europe/Berlin',?,?)",
            params![p, i % 2, 1_800_000_000 + i, i % 3 == 0],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO preferences VALUES('accounts',?,'demo','delivery:required',1)",
            [&p],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO ting_preferences VALUES('accounts',?,'',?,?)",
            params![
                p,
                format!("from:{CONTENT}"),
                ["allowed", "silent", "blocked"][i % 3]
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO keys VALUES('accounts','demo','send',?,'ab12',?,?)",
            params![
                format!("{CONTENT} {i}"),
                format!("{{\"id\":\"{}\"}}", message(i)),
                1_800_000_000 + i
            ],
        )
        .unwrap();
        if i % 4 == 0 {
            tx.execute(
                "INSERT INTO receiver_accounts VALUES('receiver_1','accounts',?,'hash-of-token')",
                [&p],
            )
            .unwrap();
        }
    }
    for i in 0..tings {
        let (who, silent) = (i % 20, i % 7 == 0);
        let session = if i % 11 == 0 {
            "\"receiver_1\""
        } else {
            "null"
        };
        let body = format!(
            "{{\"id\":\"{}\",\"data\":{{\"text\":\"{CONTENT} \\u0000 {i}\",\"session_id\":\"inner\"}},\"session_id\":{session},\"n\":1.0e2}}",
            message(i)
        );
        tx.execute("INSERT INTO tings(id,ctx,app,recipient,type,created,body,silent,read) VALUES(?,'accounts','demo',?,'demo.finished',?,?,?,?)",
            params![message(i), person(who), created(i), body, silent, i % 3 == 0]).unwrap();
        if silent {
            tx.execute(
                "INSERT INTO silent_state VALUES(?,?)",
                params![message(i), i % 2],
            )
            .unwrap();
        } else {
            // Unread ones look as if they were on their way; read ones keep what they have.
            tx.execute(
                "INSERT INTO deliveries VALUES(?,?,?,?,?,?,?,?)",
                params![
                    format!("hook_{who:02}"),
                    message(i),
                    i % 2,
                    (i % 2 == 1).then_some("receiver_1"),
                    i % 2,
                    i % 3 == 0,
                    1_790_000_000 * (i % 2),
                    i % 5 == 0
                ],
            )
            .unwrap();
        }
        if i % 13 == 0 {
            tx.execute(
                "INSERT INTO session_deliveries VALUES('receiver_1',?,NULL)",
                [message(i)],
            )
            .unwrap();
        }
    }
    tx.commit().unwrap();
    let auth = Sqlite::open(old.auth()).unwrap();
    for i in 0..12 {
        let id = format!("hash-of-session-{i}");
        auth.execute(
            "INSERT INTO account_sessions VALUES(?,?,?,?,?)",
            params![
                id,
                encrypted(i),
                i % 3 == 0,
                i % 6 == 0,
                "https://accounts.example"
            ],
        )
        .unwrap();
        auth.execute(
            "INSERT INTO account_logins VALUES(?,?,?,?)",
            params![
                format!("login-{i}"),
                format!("hash-of-{i}"),
                encrypted(i + 100),
                id
            ],
        )
        .unwrap();
        auth.execute(
            "INSERT INTO account_exchanges VALUES(?,?)",
            params![format!("login-{i}"), format!("hash-of-{i}")],
        )
        .unwrap();
    }
}

/// What the old server itself makes of the files when it starts again: the right answer.
fn restarted(old: &Old) -> BTreeMap<&'static str, Rows> {
    let old = old.copy();
    let db = old.open();
    let statements = RESTART.lines().filter(|line| {
        let legacy = db.prepare("SELECT 1 FROM legacy_types").is_ok();
        !line.starts_with("--") && (legacy || !line.contains("legacy_types"))
    });
    db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    for statement in statements {
        db.execute_batch(statement).unwrap();
    }
    // Store::initialize_namespaces
    let names: Vec<(String, String, String)> = db
        .prepare("SELECT ctx,prefix,owner_app FROM type_namespaces UNION SELECT ctx,name,app FROM types UNION SELECT DISTINCT ctx,type,app FROM tings")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for (ctx, name, owner) in names {
        let prefix = name
            .split_once('.')
            .map_or(name.as_str(), |(prefix, _)| prefix);
        db.execute(
            "INSERT OR IGNORE INTO type_namespaces VALUES(?,?,?)",
            params![ctx, prefix, owner],
        )
        .unwrap();
    }
    db.execute("ATTACH ? AS auth", [old.auth().to_str().unwrap()])
        .unwrap();
    let mut all = BTreeMap::new();
    for (table, key, columns) in TABLES {
        let columns: Vec<_> = columns
            .split(' ')
            .map(|c| c.split_once(':').unwrap_or((c, "")))
            .collect();
        let values: Vec<_> = columns
            .iter()
            .map(|(name, kind)| {
                if *kind == "b" {
                    format!("hex({name})")
                } else {
                    format!("CAST({name} AS TEXT)")
                }
            })
            .collect();
        let key: Vec<_> = columns[..*key].iter().map(|(name, _)| *name).collect();
        // Postgres cannot hold these; another test looks for them in legacy_rows.
        let only = match *table {
            "deliveries" => {
                "WHERE hook IN(SELECT id FROM hooks) AND message IN(SELECT id FROM tings)"
            }
            "silent_state" => "WHERE message IN(SELECT id FROM tings)",
            _ => "",
        };
        let sql = format!(
            "SELECT {} FROM {table} {only} ORDER BY {}",
            values.join(","),
            key.join(",")
        );
        let rows = db
            .prepare(&sql)
            .unwrap()
            .query_map([], |row| (0..columns.len()).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        all.insert(*table, rows);
    }
    all
}
async fn assert_like_restart(old: &Old, new: &mut New) {
    let (expected, mut found) = (restarted(old), new.everything().await);
    for (table, rows) in expected {
        let found = found.remove(table).unwrap();
        assert_eq!(found.len(), rows.len(), "{table}");
        assert!(found == rows, "{table} differs");
    }
}

#[tokio::test]
async fn everything_arrives_as_after_a_restart_of_the_old_server() {
    let old = Old::filled(6000);
    old.change(&format!(
        "INSERT INTO tings VALUES('msg_long','accounts','demo','{0}','demo.finished','2027-01-01T00:00:00.000000Z','{{\"data\":\"'||hex(randomblob(3000000))||'\"}}',0,0);
         INSERT INTO tings VALUES('','accounts','demo','','demo.finished','2026-12-01T00:00:00.000000Z',' {{}}',0,0);
         INSERT INTO tings VALUES('msg_other_format','accounts','demo','late','demo.finished','2026-12-05T10:00:00+05:30','{{\"session_id\":\"\"}}',0,0);
         INSERT INTO tings VALUES('msg_nanos','accounts','demo','late','demo.finished','2026-12-05T04:29:59.999999999Z','{{}}',1,1);
         INSERT INTO tings VALUES('msg_anonymous','accounts','demo','session:gone','demo.finished','2026-12-02T00:00:00.000000Z','{{}}',0,0);
         INSERT INTO preferences VALUES('accounts','late','demo','app',0),('accounts','late','demo','service:build',0),('accounts','late','demo','service:nothing',1),('accounts','late','demo','type:demo.finished',1);",
        person(3)
    ));
    // Read-only, as a mounted folder can be.
    for file in [old.path(), old.auth()] {
        fs::set_permissions(file, fs::Permissions::from_mode(0o400)).unwrap();
    }
    fs::set_permissions(&old.0, fs::Permissions::from_mode(0o500)).unwrap();
    let before = old.content();
    let mut new = New::new().await;
    let text = start(&old.path(), &new.url).unwrap();
    println!("{text}");
    assert!(
        old.content() == before,
        "the old files changed, or there is a new one"
    );
    fs::set_permissions(&old.0, fs::Permissions::from_mode(0o700)).unwrap();
    assert_like_restart(&old, &mut new).await;

    assert_eq!(new.rows("tings").await, 6005);
    assert_eq!(
        new.number("SELECT max(length(body))::bigint FROM tings")
            .await,
        6_000_011
    );
    // session_id is the one at the top of the body. Bodies with \u0000 are fine, only SQL cannot parse them.
    assert_eq!(
        new.number("SELECT count(*) FROM tings WHERE session_id='receiver_1'")
            .await,
        6000 / 11 + 1
    );
    assert_eq!(
        new.number("SELECT count(*) FROM tings WHERE session_id IS NOT NULL")
            .await,
        6000 / 11 + 2
    );
    assert_eq!(new.number("SELECT count(*) FROM tings WHERE session_id='receiver_1' AND position('\"session_id\":\"receiver_1\"' in body)=0").await, 0);
    // Who had an app off keeps it off, until they change it themselves.
    assert_eq!(
        new.number("SELECT count(*) FROM grants WHERE off_by_recipient AND NOT active")
            .await,
        4
    );
    assert_eq!(
        new.number("SELECT count(*) FROM grants WHERE off_by_recipient=active")
            .await,
        0
    );
    // recipients: one row for each that has tings, with the newest time.
    assert_eq!(new.rows("recipients").await, 20 + 3);
    let newest = |i: usize| created((0..6000).rfind(|n| n % 20 == i).unwrap());
    for i in [0, 7, 19] {
        let sql = format!(
            "SELECT count(*) FROM recipients WHERE recipient='{}' AND last_created='{}'",
            person(i),
            newest(i)
        );
        assert_eq!(new.number(&sql).await, 1);
    }
    for (who, when) in [
        (person(3), "2027-01-01T00:00:00Z"),
        ("late".into(), "2026-12-05T04:30:00Z"),
        ("session:gone".into(), "2026-12-02T00:00:00Z"),
    ] {
        assert_eq!(
            new.number(&format!(
                "SELECT count(*) FROM recipients WHERE recipient='{who}' AND last_created='{when}'"
            ))
            .await,
            1,
            "{when}"
        );
    }
    // Sign-ins, byte for byte.
    for i in 0..12 {
        let payload: Vec<u8> =
            sqlx::query_scalar("SELECT payload FROM account_sessions WHERE id=$1")
                .bind(format!("hash-of-session-{i}"))
                .fetch_one(&mut new.pg)
                .await
                .unwrap();
        assert!(payload == encrypted(i));
    }
    assert_eq!(
        new.number("SELECT count(*) FROM account_sessions WHERE revoke_after=0")
            .await,
        12
    );
    // Rules for a whole service: one per type now, and the old rows are kept.
    assert_eq!(
        new.number("SELECT count(*) FROM ting_preferences WHERE recipient='late'")
            .await,
        3
    );
    assert_eq!(
        new.number("SELECT count(*) FROM legacy_rows WHERE source='preferences'")
            .await,
        2
    );
    // Live connections and their rights are gone, as after a restart, and the program says so.
    for table in [
        "receiver_sessions",
        "receiver_accounts",
        "session_deliveries",
        "receiver_events",
        "copies",
    ] {
        assert_eq!(new.rows(table).await, 0);
    }
    for line in [
        "1  grants: not copied",
        "1  ting_preferences: not copied",
        "1  silent_schedules: not copied",
        "1  receiver_sessions: not copied",
        "5  receiver_accounts: not copied",
        "462  session_deliveries: not copied",
        "5  hooks: taken off their connection",
        "2  tings: created is written in another way",
        "1  silent_state: added",
        "2  ting_preferences: added from preferences\n",
        "1  ting_preferences: added from preferences for a whole service",
        "2  preferences: kept in legacy_rows",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    // The database knows what was compared.
    let summary: serde_json::Value =
        serde_json::from_str(&new.text("SELECT summary FROM data_moves").await.unwrap()).unwrap();
    assert_eq!(summary["tables"]["tings"]["rows"], 6005);
    assert!(text.contains(summary["tables"]["tings"]["sha256"].as_str().unwrap()));
    assert_eq!(sums(&text).len(), 19);
    new.done().await;
}

#[tokio::test]
async fn running_twice_changes_nothing_and_later_changes_arrive() {
    let old = Old::filled(2500);
    let mut new = New::new().await;
    let first = start(&old.path(), &new.url).unwrap();
    let before = new.everything().await;
    let second = start(&old.path(), &new.url).unwrap();
    assert_eq!(sums(&first), sums(&second));
    let mut after = new.everything().await;
    assert_eq!(after["data_moves"].len(), 2);
    after.insert("data_moves", before["data_moves"].clone());
    assert!(before == after);

    // The old server went on: new, changed and deleted rows in many tables.
    let gone = message(4);
    old.change(&format!(
        "DELETE FROM deliveries WHERE message='{gone}'; DELETE FROM session_deliveries WHERE message='{gone}'; DELETE FROM tings WHERE id='{gone}';
         DELETE FROM grants WHERE id='sub_3'; DELETE FROM keys WHERE rowid<5;
         DELETE FROM tings WHERE recipient='{0}' AND id NOT IN(SELECT message FROM deliveries) AND id NOT IN(SELECT message FROM silent_state);
         UPDATE tings SET read=1 WHERE rowid%4=1; UPDATE deliveries SET read=1,delivery=1 WHERE rowid%9=1;
         UPDATE types SET description='new' WHERE name='demo.finished'; UPDATE hooks SET state='detached' WHERE id='hook_02';
         INSERT INTO tings VALUES('msg_new','accounts','demo','{0}','demo.finished','2026-12-30T00:00:00.000000Z','{{}}',0,0);
         INSERT INTO deliveries(hook,message) VALUES('hook_01','msg_new');",
        person(1)
    ));
    old.change_auth("DELETE FROM account_logins WHERE id='login-3'; UPDATE account_sessions SET payload=x'00ff10',revoked=1 WHERE id='hash-of-session-5'");
    let third = start(&old.path(), &new.url).unwrap();
    assert_ne!(sums(&first), sums(&third));
    assert_like_restart(&old, &mut new).await;
    assert_eq!(
        new.number(&format!("SELECT count(*) FROM tings WHERE id='{gone}'"))
            .await,
        0
    );
    assert_eq!(new.number(&format!("SELECT count(*) FROM recipients WHERE recipient='{}' AND last_created='2026-12-30T00:00:00Z'", person(1))).await, 1);
    assert_eq!(new.rows("data_moves").await, 3);
    new.done().await;
}

#[tokio::test]
async fn stops_when_postgres_has_other_rows() {
    let old = Old::filled(300);
    let mut new = New::new().await;
    // `ting-server migrate` claims type prefixes. The same ones are in the old file.
    new.run("INSERT INTO type_namespaces VALUES('accounts','cells','silicon-cells')")
        .await;
    let foreign = [
        (
            "tings",
            "INSERT INTO tings VALUES('msg_x','accounts','demo','somebody','demo.finished','2026-12-30T00:00:00.000000Z','{}',false,false,NULL)",
        ),
        (
            "grants",
            "INSERT INTO grants VALUES('sub_x','accounts','demo','somebody',true)",
        ),
        (
            "recipients",
            "INSERT INTO recipients VALUES('accounts','somebody')",
        ),
        (
            "type_namespaces",
            "INSERT INTO type_namespaces VALUES('accounts','new','silicon-new')",
        ),
        (
            "receiver_sessions",
            "INSERT INTO receiver_sessions VALUES('r','2026-12-30T00:00:00.000000Z','copy_x')",
        ),
        (
            "types",
            "INSERT INTO types VALUES('accounts','demo','demo.finished','another description')",
        ),
    ];
    for (table, sql) in foreign {
        new.run(sql).await;
        let before = new.everything().await;
        let error = start(&old.path(), &new.url).unwrap_err();
        assert!(
            error.contains(table)
                && error.contains("Use an empty database")
                && error.contains("Nothing was changed"),
            "{error}"
        );
        assert!(before == new.everything().await);
        new.run(&format!(
            "DELETE FROM {table} WHERE NOT ({table}::text LIKE '%silicon-cells%')"
        ))
        .await;
    }
    start(&old.path(), &new.url).unwrap();
    // After a move even a deleted or changed row means that somebody used the new server.
    let used = [
        ("grants", "DELETE FROM grants WHERE id='sub_2'".to_owned()),
        (
            "tings",
            format!("UPDATE tings SET read=NOT read WHERE id='{}'", message(7)),
        ),
        (
            "silent_schedules",
            "UPDATE silent_schedules SET next_at=next_at+1".into(),
        ),
    ];
    for (table, sql) in used {
        new.run(&format!("CREATE TABLE saved AS SELECT * FROM {table}"))
            .await;
        new.run(&sql).await;
        let before = new.everything().await;
        let error = start(&old.path(), &new.url).unwrap_err();
        assert!(
            error.contains(&format!(
                "Table {table} in Postgres changed since the last move"
            )),
            "{error}"
        );
        assert!(before == new.everything().await);
        match table {
            "tings" => new.run(&sql).await,
            _ => {
                new.run(&format!(
                    "DELETE FROM {table}; INSERT INTO {table} SELECT * FROM saved"
                ))
                .await
            }
        }
        new.run("DROP TABLE saved").await;
    }
    start(&old.path(), &new.url).unwrap();
    new.done().await;
}

#[tokio::test]
async fn waits_for_no_server_and_no_second_move() {
    let old = Old::filled(50);
    let mut new = New::new().await;
    new.run("INSERT INTO copies VALUES('copy_x',now()-interval '20 seconds')")
        .await;
    let error = start(&old.path(), &new.url).unwrap_err();
    assert!(
        error.contains("1 copies of ting-server use this database"),
        "{error}"
    );
    // A copy that crashed long ago does not matter.
    new.run("UPDATE copies SET seen=now()-interval '2 minutes'")
        .await;
    new.run(&format!(
        "SELECT pg_advisory_lock({})",
        i64::from_be_bytes(*b"Tingmove")
    ))
    .await;
    let error = start(&old.path(), &new.url).unwrap_err();
    assert!(
        error.contains("Another ting-move-data is working"),
        "{error}"
    );
    new.run("SELECT pg_advisory_unlock_all()").await;
    assert_eq!(new.rows("tings").await, 0);
    let practice = |text: &str| text.contains("practice copy: a server on it sends nothing");
    assert!(practice(
        &start_with(&old.path(), &new.url, &["--practice"]).unwrap()
    ));
    let marked = "SELECT count(*) FROM data_moves WHERE (summary::jsonb->>'practice')::boolean";
    assert_eq!(new.number(marked).await, 1);
    // Nobody used it, so it can still become the real one.
    assert!(!practice(&start(&old.path(), &new.url).unwrap()));
    assert_eq!(new.rows("copies").await, 1);
    new.done().await;
}

#[tokio::test]
async fn stops_at_every_value_that_postgres_cannot_have() {
    let good = Old::filled(60);
    let mut new = New::new().await;
    let empty = new.everything().await;
    let main = [
        (
            "UPDATE tings SET recipient=NULL WHERE rowid=5",
            "table tings, row 5: recipient is NULL",
        ),
        (
            "UPDATE tings SET read=NULL WHERE rowid=6",
            "table tings, row 6: read is NULL",
        ),
        (
            "INSERT INTO tings(rowid,id) VALUES(900,NULL)",
            "table tings, row 900: id is NULL",
        ),
        (
            "UPDATE tings SET silent=2 WHERE rowid=5",
            "table tings, row 5: silent is neither 0 nor 1",
        ),
        (
            "UPDATE tings SET read='yes' WHERE rowid=5",
            "table tings, row 5: read has a value of the wrong type",
        ),
        (
            "UPDATE tings SET body=CAST(body AS BLOB) WHERE rowid=5",
            "table tings, row 5: body has a value of the wrong type",
        ),
        (
            "UPDATE tings SET body=body||char(0) WHERE rowid=5",
            "table tings, row 5: body has a NUL character",
        ),
        (
            "UPDATE tings SET recipient=CAST(x'64ff' AS TEXT) WHERE rowid=5",
            "table tings, row 5: recipient is not valid UTF-8",
        ),
        (
            "UPDATE tings SET body='[]' WHERE rowid=5",
            "table tings, row 5: body is not a JSON object",
        ),
        (
            "UPDATE tings SET body='{' WHERE rowid=5",
            "table tings, row 5: body is not a JSON object",
        ),
        (
            "UPDATE tings SET body='' WHERE rowid=5",
            "table tings, row 5: body is not a JSON object",
        ),
        (
            "UPDATE tings SET body='{\"session_id\":5}' WHERE rowid=5",
            "table tings, row 5: body.session_id is not a text",
        ),
        (
            "UPDATE tings SET body='{\"session_id\":\"a\\u0000\"}' WHERE rowid=5",
            "table tings, row 5: body.session_id is not a text",
        ),
        (
            "UPDATE tings SET body='{\"session_id\":\"a\",\"session_id\":\"b\"}' WHERE rowid=5",
            "table tings, row 5: body is not a JSON object",
        ),
        (
            "UPDATE tings SET created='yesterday' WHERE rowid=5",
            "table tings, row 5: created is not a time",
        ),
        (
            "UPDATE tings SET created='2026-12-01 10:00:00' WHERE rowid=5",
            "table tings, row 5: created is not a time",
        ),
        (
            "UPDATE tings SET created='' WHERE rowid=5",
            "table tings, row 5: created is not a time",
        ),
        (
            "UPDATE types SET description=NULL WHERE rowid=2",
            "table types, row 2: description is NULL",
        ),
        (
            "UPDATE grants SET recipient=NULL WHERE rowid=2",
            "table grants, row 2: recipient is NULL",
        ),
        (
            "UPDATE preferences SET scope=NULL WHERE rowid=2",
            "table preferences, row 2: scope is NULL",
        ),
        (
            "UPDATE silent_schedules SET recipient=NULL WHERE rowid=2",
            "table silent_schedules, row 2: recipient is NULL",
        ),
        (
            "UPDATE hooks SET state=NULL WHERE rowid=2",
            "table hooks, row 2: state is NULL",
        ),
        (
            "UPDATE deliveries SET read=NULL WHERE rowid=2",
            "table deliveries, row 2: read is NULL",
        ),
        (
            "UPDATE keys SET expires='soon' WHERE rowid=2",
            "table keys, row 2: expires has a value of the wrong type",
        ),
        (
            "UPDATE keys SET expires=1.5 WHERE rowid=2",
            "table keys, row 2: expires has a value of the wrong type",
        ),
        (
            "UPDATE cursors SET position=7",
            "table cursors, row 1: position has a value of the wrong type",
        ),
        // Postgres itself refuses this one: too long for its index.
        (
            "UPDATE ting_preferences SET scope=hex(randomblob(9000)) WHERE rowid=7",
            "table ting_preferences, row 7: Postgres refuses it",
        ),
        (
            "UPDATE type_namespaces SET owner_app='other' WHERE prefix='demo'",
            "1 type prefixes have two owners",
        ),
        (
            "CREATE TABLE extra(a)",
            "has a table this program does not know: extra",
        ),
        (
            "ALTER TABLE tings ADD COLUMN extra",
            "table tings has a column this program does not know: extra",
        ),
        (
            "ALTER TABLE hooks DROP COLUMN session",
            "table hooks has no column session",
        ),
        (
            "DROP TABLE cursors",
            "is not a file of Ting 0.4: it has no table cursors",
        ),
        (
            "ALTER TABLE tings ADD COLUMN org TEXT",
            "The file is from before Silicon Accounts",
        ),
    ];
    let auth = [
        (
            "UPDATE account_sessions SET payload='text' WHERE rowid=3",
            "table account_sessions, row 3: payload has a value of the wrong type",
        ),
        (
            "INSERT INTO account_exchanges(rowid,id,credential_hash) VALUES(50,NULL,'x')",
            "table account_exchanges, row 50: id is NULL",
        ),
        (
            "DROP INDEX account_login_credential; UPDATE account_logins SET credential_hash='hash-of-1' WHERE rowid=6",
            "Postgres refuses it",
        ),
        ("DROP TABLE account_logins", "has no table account_logins"),
        (
            "CREATE TABLE extra(a)",
            "has a table this program does not know: extra",
        ),
    ];
    let cases = main
        .map(|case| (true, case))
        .into_iter()
        .chain(auth.map(|case| (false, case)));
    for (main, (sql, expected)) in cases {
        let old = good.copy();
        match main {
            true => old.change(sql),
            false => old.change_auth(sql),
        }
        let error = start(&old.path(), &new.url).expect_err(sql);
        assert!(
            error.contains(expected) && error.contains("Nothing was changed"),
            "{sql}\n{error}"
        );
    }
    assert!(empty == new.everything().await);
    // Nothing was wrong with the rest.
    start(&good.path(), &new.url).unwrap();
    new.done().await;
}

#[tokio::test]
async fn finds_a_difference_made_on_purpose() {
    let old = Old::filled(1500);
    let mut new = New::new().await;
    let empty = new.everything().await;
    let one = message(1234);
    // Postgres changes, forgets or invents a row while it is written.
    let tricks = [
        ("tings", format!("IF NEW.id='{one}' THEN NEW.body=NEW.body||' '; END IF; RETURN NEW;"), "table tings, row 1235: body is different in Postgres"),
        ("tings", format!("IF NEW.id='{}' THEN RETURN NULL; END IF; RETURN NEW;", message(1400)), ": Postgres refuses it"),
        ("keys", "IF NEW.key LIKE '% 7' THEN NEW.expires=NEW.expires+1; END IF; RETURN NEW;".into(), "table keys, row 8: expires is different in Postgres"),
        ("cursors", "RETURN NULL;".into(), "table cursors, row 1: it is missing in table cursors in Postgres"),
        ("hooks", "IF NEW.id='hook_05' THEN INSERT INTO hooks VALUES('hook_050','accounts','x','paused',NULL,NULL); END IF; RETURN NEW;".into(), "table hooks: Postgres has a row that the old file does not have"),
        ("account_sessions", "NEW.payload=set_byte(NEW.payload,599,(get_byte(NEW.payload,599)+1)%256); RETURN NEW;".into(), "table account_sessions, row 1: payload is different in Postgres"),
        ("recipients", "NEW.last_created=NEW.last_created-interval '1 microsecond'; RETURN NEW;".into(), "table tings, row "),
    ];
    for (table, trick, expected) in tricks {
        new.run(&format!("CREATE FUNCTION trick() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN {trick} END $$; CREATE TRIGGER trick BEFORE INSERT ON {table} FOR EACH ROW EXECUTE FUNCTION trick()")).await;
        let error = start(&old.path(), &new.url).expect_err(expected);
        assert!(error.contains(expected), "{expected}\n{error}");
        new.run(&format!(
            "DROP TRIGGER trick ON {table}; DROP FUNCTION trick()"
        ))
        .await;
        assert!(
            empty == new.everything().await,
            "something stayed in Postgres"
        );
    }
    new.done().await;
}

#[tokio::test]
async fn stops_when_a_file_is_not_a_finished_copy() {
    let mut new = New::new().await;
    let old = Old::filled(100);
    let stops = |path: &Path, expected: &str| {
        let error = start(path, &new.url).expect_err(expected);
        assert!(
            error.contains(expected) && error.contains("Nothing was changed"),
            "{expected}\n{error}"
        );
    };
    stops(
        &old.0.join("nothing.sqlite"),
        "nothing.sqlite cannot be opened",
    );
    assert!(!old.0.join("nothing.sqlite").exists());
    let other = old.copy();
    fs::remove_file(other.auth()).unwrap();
    stops(&other.path(), "ting.sqlite.auth cannot be opened");
    assert!(!other.auth().exists());
    fs::write(other.auth(), "").unwrap();
    stops(
        &other.path(),
        "is not a file of Ting 0.4: it has no table account_sessions",
    );
    fs::write(other.path(), "no database, just a text that is long enough for a header of SQLite, which has one hundred bytes in all").unwrap();
    stops(&other.path(), "is not a whole SQLite file");
    // A copy that stopped in the middle.
    let mut half = fs::read(old.path()).unwrap();
    half.truncate(half.len() / 2);
    fs::write(other.path(), half).unwrap();
    stops(&other.path(), "ting.sqlite is ");

    // A server is still writing: the newest rows are only in the -wal file.
    let live = old.open();
    live.execute("UPDATE tings SET read=1", []).unwrap();
    let before = old.content();
    assert!(!before["ting.sqlite-wal"].is_empty());
    stops(&old.path(), "ting.sqlite-wal holds changes that are not in");
    assert!(before == old.content());
    // SQLite's own copy of the running database is fine.
    let copy = Old::new("", AUTH);
    fs::remove_file(copy.path()).unwrap();
    live.execute("VACUUM INTO ?", [copy.path().to_str().unwrap()])
        .unwrap();
    start(&copy.path(), &new.url).unwrap();
    drop(live);
    // The same for the sign-ins, and for a change that was interrupted.
    let live = Sqlite::open(old.auth()).unwrap();
    live.execute("UPDATE account_sessions SET revoked=1", [])
        .unwrap();
    stops(
        &old.path(),
        "ting.sqlite.auth-wal holds changes that are not in",
    );
    drop(live);
    fs::write(old.0.join("ting.sqlite-journal"), "x").unwrap();
    stops(
        &old.path(),
        "ting.sqlite-journal holds changes that are not in",
    );
    new.run("SELECT 1").await;
    new.done().await;
}

#[tokio::test]
async fn stops_without_the_new_schema() {
    let old = Old::filled(20);
    let mut new = New::without_schema().await;
    let error = start(&old.path(), &new.url).unwrap_err();
    assert!(error.contains("Run `ting-server migrate` first"), "{error}");
    new.run(SCHEMA).await;
    new.run("ALTER TABLE tings ADD COLUMN later text").await;
    let error = start(&old.path(), &new.url).unwrap_err();
    assert!(
        error.contains("Table tings in Postgres has other columns"),
        "{error}"
    );
    new.run("ALTER TABLE tings DROP COLUMN later").await;
    start(&old.path(), &new.url).unwrap();
    new.done().await;
}

#[tokio::test]
async fn fills_in_what_the_first_version_did_not_have() {
    let old = Old::new(FIRST_STORE, FIRST_AUTH);
    old.change(
        "INSERT INTO types VALUES('accounts','demo','demo.build.finished','a'),('accounts','demo','demo.build.failed','b'),('accounts','demo','demo.other','c');
         INSERT INTO tings VALUES('msg_1','accounts','demo','anna','demo.build.finished','2026-10-11T00:00:00.000000Z','{}',1,0),('msg_2','accounts','older','anna','older.type','2026-10-12T00:00:00.000000Z','{}',0,0);
         INSERT INTO hooks VALUES('hook_1','accounts','anna','connected','r','s');
         INSERT INTO deliveries VALUES('hook_1','msg_2',1,'r',1,0,1790000000);
         INSERT INTO preferences VALUES('accounts','anna','demo','service:build',0),('accounts','anna','demo','type:demo.build.failed',1),('accounts','anna','demo','app',1);",
    );
    old.change_auth("INSERT INTO account_sessions(id,payload) VALUES('hash-of-1',x'0001ff')");
    let mut new = New::new().await;
    let text = start(&old.path(), &new.url).unwrap();
    for note in [
        "no table type_namespaces",
        "no table type_schemas",
        "no table silent_state",
        "no table silent_schedules",
        "no column deliveries.digest",
        "no column account_sessions.accounts",
    ] {
        assert!(text.contains(note), "{note}\n{text}");
    }
    assert_eq!(
        new.dump("type_namespaces", 2, "prefix owner_app")
            .await
            .len(),
        2
    );
    assert_eq!(
        new.number("SELECT count(*) FROM silent_state WHERE message='msg_1' AND NOT sent")
            .await,
        1
    );
    assert_eq!(new.number("SELECT count(*) FROM deliveries WHERE offered AND NOT delivery AND NOT read AND NOT digest AND last_offer=0 AND offer_receiver IS NULL").await, 1);
    let scopes = new.dump("ting_preferences", 2, "scope mode").await;
    let scopes: Vec<_> = scopes
        .iter()
        .map(|row| (row[0].as_deref().unwrap(), row[1].as_deref().unwrap()))
        .collect();
    assert_eq!(
        scopes,
        [
            ("app", "allowed"),
            ("type:demo.build.failed", "allowed"),
            ("type:demo.build.finished", "silent")
        ]
    );
    assert_eq!(
        new.text("SELECT accounts FROM account_sessions")
            .await
            .unwrap(),
        ting_client::endpoints::ACCOUNTS_BACKEND.default
    );
    assert!(
        text.contains(ting_client::endpoints::ACCOUNTS_BACKEND.default),
        "{text}"
    );
    new.done().await;
}

#[tokio::test]
async fn keeps_rows_from_before_accounts_and_rows_that_belong_to_nothing() {
    let old = Old::filled(40);
    old.change(BEFORE_ACCOUNTS);
    old.change_auth(BEFORE_ACCOUNTS_AUTH);
    old.change(&format!(
        "INSERT INTO legacy_types VALUES('production','a','demo','demo.finished','is there already'),('production','a','older','older.type','first'),('production','b','older','older.type','second'),('testing','a','demo','demo.never','x');
         INSERT INTO legacy_tings VALUES('msg_old','production','tos','demo','si:x','demo.a','2026-09-22T00:00:00Z','{CONTENT} \"quoted\"'||char(0),NULL,1);
         INSERT INTO legacy_cursors(rowid,id,position,boundary) VALUES(77,NULL,1.5,CAST(x'61ff' AS TEXT)),(78,'',9e999,''),(79,'a',1.0,'b');
         INSERT INTO legacy_receiver_operations VALUES('op','c','f',x'00ff');
         INSERT INTO legacy_public_identifier_migration VALUES(16,'c','m',-9223372036854775808);
         INSERT INTO deliveries VALUES('hook_00','msg_gone',1,'r',1,0,5,0),('hook_gone','{0}',0,NULL,0,1,0,1),(NULL,NULL,'x',NULL,0,0,0,0);
         INSERT INTO silent_state VALUES('msg_gone',1);",
        message(3)
    ));
    old.change_auth("INSERT INTO sessions VALUES('hash-of-old',x'0102',1,0); INSERT INTO logins VALUES('l','hash-of-slt',5,NULL,x''); INSERT INTO invalidated_logins VALUES('l')");
    let mut new = New::new().await;
    let text = start(&old.path(), &new.url).unwrap();
    assert_like_restart(&old, &mut new).await;
    assert_eq!(
        new.text("SELECT description FROM types WHERE name='older.type'")
            .await
            .unwrap(),
        "first"
    );
    let kept = new.dump("legacy_rows", 2, "source number value").await;
    let kept: BTreeMap<(&str, &str), &str> = kept
        .iter()
        .map(|row| {
            (
                (row[0].as_deref().unwrap(), row[1].as_deref().unwrap()),
                row[2].as_deref().unwrap(),
            )
        })
        .collect();
    assert_eq!(kept.len(), 4 + 1 + 3 + 1 + 1 + 3 + 1 + 3);
    let ting = format!(
        "{{\"id\":\"msg_old\",\"ctx\":\"production\",\"org\":\"tos\",\"app\":\"demo\",\"recipient\":\"si:x\",\"type\":\"demo.a\",\"created\":\"2026-09-22T00:00:00Z\",\"body\":\"{CONTENT} \\\"quoted\\\"\\u0000\",\"silent\":null,\"read\":1}}"
    );
    for (key, value) in [
        (("legacy_tings", "1"), ting.as_str()),
        (
            ("legacy_cursors", "77"),
            r#"{"id":null,"binding":null,"position":1.5,"boundary":{"text_base64":"Yf8="},"expires":null}"#,
        ),
        (
            ("legacy_cursors", "78"),
            r#"{"id":"","binding":null,"position":{"real":"inf"},"boundary":"","expires":null}"#,
        ),
        (
            ("legacy_cursors", "79"),
            r#"{"id":"a","binding":null,"position":1,"boundary":"b","expires":null}"#,
        ),
        (
            ("legacy_receiver_operations", "1"),
            r#"{"id":"op","ctx":"c","fingerprint":"f","response":{"base64":"AP8="}}"#,
        ),
        (
            ("legacy_public_identifier_migration", "16"),
            r#"{"version":16,"checksum":"c","manifest":"m","completed":-9223372036854775808}"#,
        ),
        (
            ("auth.sessions", "1"),
            r#"{"id":"hash-of-old","payload":{"base64":"AQI="},"revoked":1,"revoke_pending":0}"#,
        ),
        (
            ("auth.logins", "1"),
            r#"{"id":"l","slt_hash":"hash-of-slt","created":5,"payload":null,"response":{"base64":""}}"#,
        ),
        (("silent_state", "7"), r#"{"message":"msg_gone","sent":1}"#),
    ] {
        assert_eq!(kept.get(&key), Some(&value), "{key:?}");
    }
    let orphan = r#"{"hook":"hook_00","message":"msg_gone","offered":1,"offer_receiver":"r","delivery":1,"read":0,"last_offer":5,"digest":0}"#;
    assert!(
        kept.iter()
            .any(|((source, _), value)| *source == "deliveries" && *value == orphan)
    );
    assert!(
        text.contains("3  deliveries: kept in legacy_rows: their hook or ting is gone"),
        "{text}"
    );
    assert!(text.contains("1  types: added from legacy_types"), "{text}");
    new.done().await;
}

/// The real copy is opened with the flags of an old server too, so the fixtures must be what it writes.
#[test]
fn old_databases_use_wal_as_the_old_server_does() {
    let old = Old::filled(1);
    let db = Sqlite::open_with_flags(old.path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mode: String = db
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}
