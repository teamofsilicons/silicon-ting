//! What goes where: for every table in Postgres, how its rows are read from the old files.
//!
//! Each query gives the columns in the order of `columns` (the key first), then the row number in the
//! old table and, for a row that is not an exact copy, a note that says why. Notes are counted and
//! shown; a note that starts with "added" marks a row that the old table does not have.
use crate::source::Source;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Flag,
    Int,
    Bytes,
    Time,
}
pub struct Column {
    pub name: &'static str,
    pub kind: Kind,
    pub null: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum File {
    Main,
    Auth,
}
pub struct Part {
    pub file: File,
    /// The old table that the row numbers belong to.
    pub origin: String,
    /// Set for `legacy_rows`: the query gives the row number and then every column of the old table.
    pub json: Option<String>,
    pub sql: String,
}
pub struct Table {
    pub name: &'static str,
    /// So many of the first columns are the key.
    pub key: usize,
    pub columns: Vec<Column>,
    pub parts: Vec<Part>,
    /// Counts the old rows without using the queries above, to prove that those miss none.
    pub count: Vec<(File, String)>,
    /// Old rows that do not get into this table, and why.
    pub left_out: Vec<(&'static str, String)>,
}

/// `name`, `name:kind`; a `?` at the end allows NULL.
fn columns(list: &'static str) -> Vec<Column> {
    let column = |word: &'static str| {
        let (word, null) = word.strip_suffix('?').map_or((word, false), |w| (w, true));
        let (name, kind) = word.split_once(':').unwrap_or((word, "text"));
        let kind = match kind {
            "text" => Kind::Text,
            "flag" => Kind::Flag,
            "int" => Kind::Int,
            "bytes" => Kind::Bytes,
            "time" => Kind::Time,
            _ => unreachable!("unknown kind {kind}"),
        };
        Column { name, kind, null }
    };
    list.split_whitespace().map(column).collect()
}
fn table(
    file: File,
    name: &'static str,
    key: usize,
    list: &'static str,
    sql: impl Into<String>,
) -> Table {
    Table {
        name,
        key,
        columns: columns(list),
        parts: vec![Part {
            file,
            origin: name.into(),
            json: None,
            sql: sql.into(),
        }],
        count: vec![(file, format!("SELECT count(*) FROM {name} NOT INDEXED"))],
        left_out: vec![],
    }
}

/// `IS NOT TRUE` keeps rows where the answer is NULL, so that they are reported and not forgotten.
const SESSION: &str = "(recipient LIKE 'session:%') IS TRUE";
const NO_SESSION: &str = "(recipient LIKE 'session:%') IS NOT TRUE";
const SERVICE: &str = "(scope LIKE 'service:%') IS TRUE";
const DELIVERY: &str = "(EXISTS(SELECT 1 FROM hooks h WHERE h.id=d.hook) AND EXISTS(SELECT 1 FROM tings t WHERE t.id=d.message))";
const STATE: &str = "EXISTS(SELECT 1 FROM tings t WHERE t.id=s.message)";
pub const DEAD_SESSION: &str = "not copied: they belong to a connection that ended";

/// In an order that the foreign keys accept, and where a bad old row is found in its own table first.
pub fn all(source: &Source) -> Vec<Table> {
    use File::{Auth, Main};
    let types = types(source);
    let digest = source.column("deliveries", "digest");
    let default_pending = source.column("silent_schedules", "default_pending");
    let accounts = source.column("account_sessions", "accounts");

    let mut tables = vec![
        table(
            Main,
            "types",
            2,
            "ctx name app description",
            format!("{types} ORDER BY 1,2"),
        ),
        table(
            Main,
            "type_schemas",
            2,
            "ctx name schema",
            "SELECT ctx,name,schema,rowid,NULL FROM type_schemas ORDER BY ctx,name",
        ),
        Table {
            left_out: vec![(DEAD_SESSION, format!("SELECT count(*) FROM grants WHERE {SESSION}"))],
            ..table(
                Main,
                "grants",
                1,
                "id ctx app recipient active:flag off_by_recipient:flag",
                // The old server did not write down who switched an app off. As the recipient's own
                // choice it stays off until they change it, so nobody gets tings they did not want.
                format!("SELECT id,ctx,app,recipient,active,CASE active WHEN 0 THEN 1 ELSE 0 END,rowid,NULL FROM grants WHERE {NO_SESSION} ORDER BY id"),
            )
        },
        Table {
            left_out: vec![(
                "kept in legacy_rows: rules for a whole service, replaced by one per type",
                format!("SELECT count(*) FROM preferences WHERE {SERVICE}"),
            )],
            ..table(
                Main,
                "preferences",
                4,
                "ctx recipient app scope enabled:flag",
                "SELECT ctx,recipient,app,scope,enabled,rowid,NULL FROM preferences WHERE (scope LIKE 'service:%') IS NOT TRUE ORDER BY ctx,recipient,app,scope",
            )
        },
        Table {
            left_out: vec![(DEAD_SESSION, format!("SELECT count(*) FROM ting_preferences WHERE {SESSION}"))],
            ..table(
                Main,
                "ting_preferences",
                4,
                "ctx recipient app scope mode",
                format!("SELECT ctx,recipient,app,scope,mode,number,note FROM (
                    SELECT ctx,recipient,app,scope,mode,rowid AS number,NULL AS note FROM ting_preferences
                    UNION ALL SELECT ctx,recipient,app,scope,CASE enabled WHEN 1 THEN 'allowed' ELSE 'silent' END,rowid,'added from preferences' FROM preferences p
                      WHERE scope<>'delivery:required' AND scope NOT LIKE 'service:%'
                      AND NOT EXISTS(SELECT 1 FROM ting_preferences o WHERE o.ctx=p.ctx AND o.recipient=p.recipient AND o.app=p.app AND o.scope=p.scope)
                    UNION ALL SELECT ctx,recipient,app,scope,mode,number,note FROM (
                      SELECT p.ctx,p.recipient,p.app,'type:'||t.name AS scope,CASE p.enabled WHEN 1 THEN 'allowed' ELSE 'silent' END AS mode,min(p.rowid) AS number,'added from preferences for a whole service' AS note
                      FROM preferences p JOIN types t ON t.ctx=p.ctx AND t.app=p.app AND substr(t.name,instr(t.name,'.')+1) LIKE substr(p.scope,9)||'.%'
                      WHERE p.scope LIKE 'service:%'
                      AND NOT EXISTS(SELECT 1 FROM ting_preferences o WHERE o.ctx=p.ctx AND o.recipient=p.recipient AND o.app=p.app AND o.scope='type:'||t.name)
                      AND NOT EXISTS(SELECT 1 FROM preferences o WHERE o.ctx=p.ctx AND o.recipient=p.recipient AND o.app=p.app AND o.scope='type:'||t.name)
                      GROUP BY p.ctx,p.recipient,p.app,t.name)
                  ) WHERE {NO_SESSION} ORDER BY 1,2,3,4"),
            )
        },
        Table {
            left_out: vec![(DEAD_SESSION, format!("SELECT count(*) FROM silent_schedules WHERE {SESSION}"))],
            ..table(
                Main,
                "silent_schedules",
                2,
                "ctx recipient enabled:flag time timezone next_at:int default_pending:flag",
                format!("SELECT ctx,recipient,enabled,time,timezone,next_at,{default_pending},rowid,NULL FROM silent_schedules WHERE {NO_SESSION} ORDER BY ctx,recipient"),
            )
        },
        // `source.rs` reads session_id from the body.
        table(
            Main,
            "tings",
            1,
            "id ctx app recipient type created body silent:flag read:flag session_id?",
            "SELECT id,ctx,app,recipient,type,created,body,silent,read,NULL,rowid,NULL FROM tings ORDER BY id",
        ),
        // One row per ting here; `source.rs` keeps the newest of each recipient.
        Table {
            name: "recipients",
            key: 2,
            columns: columns("ctx recipient last_created:time"),
            parts: vec![Part {
                file: Main,
                origin: "tings".into(),
                json: None,
                sql: "SELECT ctx,recipient,created,rowid,NULL FROM tings ORDER BY ctx,recipient".into(),
            }],
            count: vec![(Main, "SELECT count(*) FROM (SELECT DISTINCT ctx,recipient FROM tings NOT INDEXED)".into())],
            left_out: vec![],
        },
        // `Store::initialize_namespaces` of the old server.
        table(
            Main,
            "type_namespaces",
            2,
            "ctx prefix owner_app",
            format!("SELECT ctx,prefix,owner_app,rowid,NULL FROM type_namespaces
                UNION ALL SELECT ctx,prefix,app,0,'added for a type that is in use' FROM ({}) c
                WHERE NOT EXISTS(SELECT 1 FROM type_namespaces n WHERE n.ctx=c.ctx AND n.prefix=c.prefix) ORDER BY 1,2", claims(&types)),
        ),
        Table {
            left_out: vec![(
                "kept in legacy_rows: their ting is gone",
                format!("SELECT count(*) FROM silent_state s WHERE NOT {STATE}"),
            )],
            ..table(
                Main,
                "silent_state",
                1,
                "message sent:flag",
                format!("SELECT message,sent,rowid,NULL FROM silent_state s WHERE {STATE}
                    UNION ALL SELECT id,0,rowid,'added for a silent ting without one' FROM tings t WHERE silent=1
                    AND NOT EXISTS(SELECT 1 FROM silent_state s WHERE s.message=t.id) ORDER BY 1"),
            )
        },
        table(
            Main,
            "keys",
            4,
            "ctx owner kind key fingerprint response expires:int",
            "SELECT ctx,owner,kind,key,fingerprint,response,expires,rowid,NULL FROM keys ORDER BY ctx,owner,kind,key",
        ),
        table(
            Main,
            "hooks",
            1,
            "id ctx recipient state receiver? session?",
            "SELECT id,ctx,recipient,CASE WHEN state='connected' THEN 'disconnected' ELSE state END,NULL,NULL,rowid,
                CASE WHEN state='connected' OR receiver IS NOT NULL OR session IS NOT NULL THEN 'taken off their connection' END FROM hooks ORDER BY id",
        ),
        Table {
            left_out: vec![(
                "kept in legacy_rows: their hook or ting is gone",
                format!("SELECT count(*) FROM deliveries d WHERE NOT {DELIVERY}"),
            )],
            ..table(
                Main,
                "deliveries",
                2,
                "hook message offered:flag offer_receiver? delivery:flag read:flag last_offer:int digest:flag",
                format!("SELECT hook,message,offered,CASE WHEN read=0 THEN NULL ELSE offer_receiver END,CASE WHEN read=0 THEN 0 ELSE delivery END,read,
                    CASE WHEN read=0 THEN 0 ELSE last_offer END,{digest},rowid,
                    CASE WHEN read=0 AND (offer_receiver IS NOT NULL OR delivery IS NOT 0 OR last_offer IS NOT 0) THEN 'unread, ready to be offered again' END
                    FROM deliveries d WHERE {DELIVERY} ORDER BY hook,message"),
            )
        },
        table(
            Main,
            "cursors",
            1,
            "id binding position boundary expires:int",
            "SELECT id,binding,position,boundary,expires,rowid,NULL FROM cursors ORDER BY id",
        ),
        table(
            Main,
            "login_attempts",
            1,
            "id next expires:int",
            "SELECT id,next,expires,rowid,NULL FROM login_attempts ORDER BY id",
        ),
        table(
            Auth,
            "account_sessions",
            1,
            "id payload:bytes revoked:flag revoke_pending:flag accounts revoke_after:int",
            format!("SELECT id,payload,revoked,revoke_pending,{accounts},0,rowid,NULL FROM account_sessions ORDER BY id"),
        ),
        table(
            Auth,
            "account_logins",
            1,
            "id credential_hash response:bytes session",
            "SELECT id,credential_hash,response,session,rowid,NULL FROM account_logins ORDER BY id",
        ),
        table(
            Auth,
            "account_exchanges",
            1,
            "id credential_hash",
            "SELECT id,credential_hash,rowid,NULL FROM account_exchanges ORDER BY id",
        ),
    ];

    // Everything else, one JSON object per row: old tables, and rows that belong to nothing any more.
    let mut kept = vec![
        (
            Main,
            "deliveries".to_owned(),
            "deliveries".to_owned(),
            format!("deliveries d WHERE NOT {DELIVERY}"),
        ),
        (
            Main,
            "silent_state".into(),
            "silent_state".into(),
            format!("silent_state s WHERE NOT {STATE}"),
        ),
        (
            Main,
            "preferences".into(),
            "preferences".into(),
            format!("preferences WHERE {SERVICE}"),
        ),
    ];
    for (file, name) in &source.legacy {
        let label = match file {
            Main => name.clone(),
            Auth => format!("auth.{name}"),
        };
        let quoted = name.replace('"', "\"\"");
        kept.push((
            *file,
            label,
            name.clone(),
            format!("\"{quoted}\" NOT INDEXED"),
        ));
    }
    kept.sort_by(|a, b| a.1.cmp(&b.1));
    tables.push(Table {
        name: "legacy_rows",
        key: 2,
        columns: columns("source number:int value"),
        count: kept
            .iter()
            .map(|(file, _, _, rows)| (*file, format!("SELECT count(*) FROM {rows}")))
            .collect(),
        parts: kept
            .into_iter()
            .map(|(file, label, origin, rows)| Part {
                file,
                origin,
                json: Some(label),
                sql: format!("SELECT rowid,* FROM {rows} ORDER BY rowid"),
            })
            .collect(),
        left_out: vec![],
    });
    tables
}

/// The types, and those that `migration::copy_types` of the old server takes from before Accounts.
fn types(source: &Source) -> String {
    let old = if source.has("legacy_types") {
        "UNION ALL SELECT 'accounts',name,app,description,rowid,'added from legacy_types' FROM legacy_types l WHERE ctx='production'
          AND NOT EXISTS(SELECT 1 FROM types t WHERE t.ctx='accounts' AND t.name=l.name)
          AND l.rowid=(SELECT f.rowid FROM legacy_types f WHERE f.ctx='production' AND f.name IS l.name ORDER BY f.org LIMIT 1)"
    } else {
        ""
    };
    format!("SELECT ctx,name,app,description,rowid AS number,NULL AS note FROM types {old}")
}
/// Who owns which type prefix, from everything that says so. Names with three parts count too.
fn claims(types: &str) -> String {
    format!(
        "SELECT DISTINCT ctx,CASE instr(name,'.') WHEN 0 THEN name ELSE substr(name,1,instr(name,'.')-1) END AS prefix,app FROM (
            SELECT ctx,prefix AS name,owner_app AS app FROM type_namespaces UNION SELECT ctx,name,app FROM ({types}) UNION SELECT DISTINCT ctx,type,app FROM tings)"
    )
}
/// How many prefixes have two owners. The old server refuses to start then.
pub fn disputed(source: &Source) -> String {
    format!(
        "SELECT count(*) FROM (SELECT 1 FROM ({}) GROUP BY ctx,prefix HAVING count(DISTINCT app)>1)",
        claims(&types(source))
    )
}
