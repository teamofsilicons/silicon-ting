//! What Ting stores about types, subscriptions, tings and receivers. Every function works inside
//! the transaction of its caller; `db.rs` explains the locks.
use crate::{
    auth::{AppAuthority, Principal, Proof},
    db::{self, Db},
    error::{Error, Result},
    validation as v,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use uuid::Uuid;

/// The one namespace of accounts. Old records could have others.
const ACCOUNTS: &str = "accounts";
/// An instruction for the copy that holds the connection, not a message to the client.
pub const SIGNED_OUT: &str = "signed_out";
const FORTNIGHT: i64 = 14 * 86400;
/// The most tings in one message to a connection.
const BATCH: usize = 100;

// Conditions that several queries share. `t` is the ting, `d` its delivery to the hook `h`.

/// Still on its way to somebody, however old it is.
macro_rules! undelivered {
    () => {
        "((NOT t.read AND (EXISTS(SELECT 1 FROM silent_state s WHERE s.message=t.id AND NOT s.sent) OR EXISTS(SELECT 1 FROM session_deliveries d WHERE d.message=t.id))) OR EXISTS(SELECT 1 FROM deliveries d WHERE d.message=t.id AND d.digest AND NOT d.read))"
    };
}
/// Kept for three months, or one month when it is read or was silent.
macro_rules! visible {
    () => {
        concat!(
            "(",
            undelivered!(),
            " OR (t.created>=",
            months_ago!("3"),
            " AND ((NOT t.read AND NOT t.silent) OR t.created>=",
            months_ago!("1"),
            ")))"
        )
    };
}
macro_rules! expired {
    () => {
        concat!(
            "(t.created<",
            months_ago!("1"),
            " AND NOT ",
            undelivered!(),
            " AND (t.created<",
            months_ago!("3"),
            " OR ((t.read OR t.silent) AND t.created<",
            months_ago!("1"),
            ")))"
        )
    };
}
/// May be offered to the hook on its receiver.
macro_rules! open {
    () => {
        concat!(
            "NOT d.read AND (d.digest OR (t.created>=",
            months_ago!("3"),
            " AND NOT t.silent)) AND (t.session_id IS NULL OR t.session_id=h.receiver)"
        )
    };
}
/// Offered more than ten seconds ago, and the receiver has not confirmed it.
macro_rules! unconfirmed {
    () => {
        concat!(
            "d.offer_receiver=h.receiver AND NOT d.delivery AND d.last_offer<=",
            epoch!(),
            "-10"
        )
    };
}
/// The receiver works on a batch of this hook. The next one waits until all of it is read.
macro_rules! busy {
    () => {
        "EXISTS(SELECT 1 FROM deliveries a WHERE a.hook=h.id AND NOT a.read AND a.offer_receiver=h.receiver)"
    };
}
macro_rules! has_offer {
    () => {
        concat!(
            "h.state='connected' AND CASE WHEN ",
            busy!(),
            " THEN EXISTS(SELECT 1 FROM deliveries d JOIN tings t ON t.id=d.message WHERE d.hook=h.id AND ",
            open!(),
            " AND ",
            unconfirmed!(),
            ") ELSE EXISTS(SELECT 1 FROM deliveries d JOIN tings t ON t.id=d.message WHERE d.hook=h.id AND ",
            open!(),
            ") END"
        )
    };
}

pub fn id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}
/// This copy's clock, for the times that Accounts sets. Copies never compare it with each other.
pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
fn anonymous(receiver: &str) -> String {
    format!("session:{receiver}")
}
fn decode(s: &str) -> Result<Value> {
    serde_json::from_str(s).map_err(Into::into)
}
// Historical body bytes stay immutable; only typed public fields project current IDs.
fn current_body(body: &str, typ: &str, recipient: &str) -> Result<Value> {
    let mut body = decode(body)?;
    body["type"] = typ.into();
    body["for"] = if recipient.starts_with("session:") {
        Value::Null
    } else {
        recipient.into()
    };
    Ok(body)
}
fn conflict(code: &str, msg: &str) -> Error {
    Error::new(
        409,
        code,
        msg,
        "Use the original request or a new idempotency key for a new operation.",
    )
}

/// What the recipients of one batch allow, read with a single query.
#[derive(Default)]
struct Rules {
    /// Recipient, app (empty for a rule about a sender) and scope.
    modes: HashMap<(String, String, String), String>,
    /// Recipient and app.
    subscribed: HashSet<(String, String)>,
    /// The recipient switched the app off.
    off: HashSet<(String, String)>,
    required: HashSet<(String, String)>,
    without_digest: HashSet<String>,
}
impl Rules {
    async fn load<'a>(
        tx: &mut PgConnection,
        ctx: &str,
        about: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self> {
        let (mut recipients, mut apps): (Vec<&str>, Vec<&str>) = about.into_iter().unzip();
        let mut rules = Self::default();
        if recipients.is_empty() {
            return Ok(rules);
        }
        for list in [&mut recipients, &mut apps] {
            list.sort_unstable();
            list.dedup();
        }
        let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT 'mode',recipient,app,scope,mode FROM ting_preferences WHERE ctx=$1 AND recipient=ANY($2) AND (app='' OR app=ANY($3))
             UNION ALL SELECT CASE WHEN active THEN 'subscribed' ELSE 'off' END,recipient,app,'','' FROM grants WHERE ctx=$1 AND recipient=ANY($2) AND app=ANY($3) AND (active OR off_by_recipient)
             UNION ALL SELECT 'required',recipient,app,'','' FROM preferences WHERE ctx=$1 AND recipient=ANY($2) AND app=ANY($3) AND scope='delivery:required' AND enabled
             UNION ALL SELECT 'without digest',recipient,'','','' FROM silent_schedules WHERE ctx=$1 AND recipient=ANY($2) AND NOT enabled",
        )
        .bind(ctx)
        .bind(&recipients)
        .bind(&apps)
        .fetch_all(tx)
        .await?;
        for (kind, recipient, app, scope, mode) in rows {
            match kind.as_str() {
                "mode" => {
                    rules.modes.insert((recipient, app, scope), mode);
                }
                "subscribed" => {
                    rules.subscribed.insert((recipient, app));
                }
                "off" => {
                    rules.off.insert((recipient, app));
                }
                "required" => {
                    rules.required.insert((recipient, app));
                }
                _ => {
                    rules.without_digest.insert(recipient);
                }
            }
        }
        Ok(rules)
    }
    fn mode(
        &self,
        recipient: &str,
        app: &str,
        typ: &str,
        sender: Option<&str>,
    ) -> Result<&'static str> {
        let (_, tail) = typ
            .split_once('.')
            .ok_or_else(|| v_err("Invalid stored notification type."))?;
        let service = tail
            .split_once('.')
            .map(|(service, _)| format!("service:{service}"));
        let scopes = [
            Some((app, "app".to_owned())),
            Some((app, format!("type:{typ}"))),
            service.map(|service| (app, service)),
            sender.map(|sender| ("", format!("from:{sender}"))),
        ];
        let mut result = "allowed";
        for (app, scope) in scopes.into_iter().flatten() {
            let mode = self
                .modes
                .get(&(recipient.to_owned(), app.to_owned(), scope));
            match mode.map(String::as_str) {
                Some("blocked") => return Ok("blocked"),
                Some("silent") => result = "silent",
                _ => {}
            }
        }
        Ok(result)
    }
    fn subscribed(&self, recipient: &str, app: &str) -> bool {
        self.subscribed
            .contains(&(recipient.to_owned(), app.to_owned()))
    }
    fn required(&self, recipient: &str, app: &str) -> bool {
        self.required
            .contains(&(recipient.to_owned(), app.to_owned()))
    }
    fn digest(&self, recipient: &str) -> bool {
        !self.without_digest.contains(recipient)
    }
    /// Whether the app may still deliver this ting, apart from its mode.
    fn permits(&self, recipient: &str, app: &str, body: &Value) -> bool {
        self.subscribed(recipient, app)
            && (body["delivery"] != "required" || self.required(recipient, app))
    }
}

/// Tings for a connection itself, not for one of its hooks. They stay stored until `written`.
pub struct Direct {
    pub message: Value,
    pub written: Written,
    /// There is more to offer as soon as these are written.
    pub more: bool,
}
/// What was written to a connection and can be taken off its list.
#[derive(Default)]
pub struct Written {
    events: Vec<i64>,
    recipients: Vec<String>,
    tings: Vec<String>,
    digest: bool,
}
impl Written {
    pub fn events(events: Vec<i64>) -> Self {
        Self {
            events,
            ..Self::default()
        }
    }
}

/// A ting to send, after all checks that need no database.
struct Draft<'a> {
    body: &'a Value,
    typ: &'a str,
    key: &'a str,
    to: Option<&'a str>,
    target: Option<&'a str>,
    sender: Option<&'a str>,
    required: bool,
    metadata: Value,
    fingerprint: String,
}
/// What `send_many` accepted, column by column, so that each table needs only one query.
#[derive(Default)]
struct Accepted {
    ids: Vec<String>,
    recipients: Vec<String>,
    types: Vec<String>,
    created: Vec<String>,
    bodies: Vec<String>,
    silent: Vec<bool>,
    targets: Vec<Option<String>>,
    /// Tings for a connection itself: receiver and ting.
    direct: Vec<(String, String)>,
    keys: Vec<String>,
    fingerprints: Vec<String>,
    responses: Vec<String>,
}
impl Accepted {
    fn add(
        &mut self,
        draft: &Draft,
        recipient: String,
        receivers: Vec<&String>,
        created: String,
        mode: &str,
    ) -> (u16, Value) {
        let mid = id("msg");
        let silent = mode == "silent";
        let to = Some(&recipient).filter(|recipient| !recipient.starts_with("session:"));
        let status = if mode == "blocked" {
            "blocked"
        } else {
            "accepted"
        };
        let mut response = json!({"id":mid,"created_at":created,"status":status,"key":draft.key,"mode":mode,"silent":silent,"for":to,"session_id":draft.target});
        let mut full = json!({"id":mid,"created_at":created,"type":draft.typ,"data":draft.body["data"],"metadata":draft.metadata,"for":to,"from":draft.sender,"session_id":draft.target,"key":draft.key,"silent":silent,"read":false});
        if draft.required {
            response["delivery"] = "required".into();
            full["delivery"] = "required".into();
        }
        self.keys.push(draft.key.to_owned());
        self.fingerprints.push(draft.fingerprint.clone());
        self.responses.push(response.to_string());
        if mode != "blocked" {
            if !silent {
                let direct = receivers.into_iter().map(|r| (r.clone(), mid.clone()));
                self.direct.extend(direct);
            }
            self.ids.push(mid);
            self.recipients.push(recipient);
            self.types.push(draft.typ.to_owned());
            self.created.push(created);
            self.bodies.push(full.to_string());
            self.silent.push(silent);
            self.targets.push(draft.target.map(str::to_owned));
        }
        (202, response)
    }
    async fn store(self, tx: &mut PgConnection, ctx: &str, app: &str) -> Result<()> {
        if self.keys.is_empty() {
            return Ok(());
        }
        sqlx::query(concat!("INSERT INTO keys(ctx,owner,kind,key,fingerprint,response,expires) SELECT $1,$2,'send',k,f,r,", epoch!(), "+$3 FROM unnest($4::text[],$5::text[],$6::text[]) u(k,f,r) ON CONFLICT(ctx,owner,kind,key) DO UPDATE SET fingerprint=excluded.fingerprint,response=excluded.response,expires=excluded.expires"))
            .bind(ctx)
            .bind(app)
            .bind(FORTNIGHT)
            .bind(&self.keys)
            .bind(&self.fingerprints)
            .bind(&self.responses)
            .execute(&mut *tx)
            .await?;
        if self.ids.is_empty() {
            return Ok(());
        }
        sqlx::query("INSERT INTO tings(id,ctx,app,recipient,type,created,body,silent,session_id) SELECT i,$1,$2,r,t,c,b,s,o FROM unnest($3::text[],$4::text[],$5::text[],$6::text[],$7::text[],$8::boolean[],$9::text[]) u(i,r,t,c,b,s,o)")
            .bind(ctx)
            .bind(app)
            .bind(&self.ids)
            .bind(&self.recipients)
            .bind(&self.types)
            .bind(&self.created)
            .bind(&self.bodies)
            .bind(&self.silent)
            .bind(&self.targets)
            .execute(&mut *tx)
            .await?;
        if self.silent.contains(&true) {
            sqlx::query("INSERT INTO silent_state(message) SELECT i FROM unnest($1::text[],$2::boolean[]) u(i,s) WHERE s")
                .bind(&self.ids)
                .bind(&self.silent)
                .execute(&mut *tx)
                .await?;
            let quiet = self.recipients.iter().zip(&self.silent);
            let quiet: BTreeSet<&str> = quiet
                .filter(|(_, silent)| **silent)
                .map(|(recipient, _)| recipient.as_str())
                .collect();
            let quiet: Vec<&str> = quiet.into_iter().collect();
            Store::ensure_schedules(tx, ctx, &quiet).await?;
        }
        if self.silent.contains(&false) {
            sqlx::query("INSERT INTO deliveries(hook,message) SELECT h.id,u.i FROM unnest($1::text[],$2::text[],$3::boolean[],$4::text[]) u(i,r,s,o) JOIN hooks h ON h.ctx=$5 AND h.recipient=u.r WHERE NOT u.s AND (u.o IS NULL OR h.receiver=u.o)")
                .bind(&self.ids)
                .bind(&self.recipients)
                .bind(&self.silent)
                .bind(&self.targets)
                .bind(ctx)
                .execute(&mut *tx)
                .await?;
            let (receivers, tings): (Vec<String>, Vec<String>) = self.direct.into_iter().unzip();
            sqlx::query("INSERT INTO session_deliveries(receiver,message) SELECT r,m FROM unnest($1::text[],$2::text[]) u(r,m)")
                .bind(receivers)
                .bind(tings)
                .execute(&mut *tx)
                .await?;
            // The connections that get one of them, and everybody who watches one of the inboxes.
            sqlx::query("SELECT pg_notify('ting_wake',w) FROM (
                SELECT 'r:'||receiver AS w FROM session_deliveries WHERE message=ANY($1)
                UNION SELECT 'r:'||h.receiver FROM deliveries d JOIN hooks h ON h.id=d.hook WHERE d.message=ANY($1) AND h.receiver IS NOT NULL
                UNION SELECT 'i:'||t.recipient FROM tings t JOIN receiver_accounts a ON a.ctx=t.ctx AND a.recipient=t.recipient WHERE t.id=ANY($1) AND NOT t.silent) wake")
                .bind(&self.ids)
                .execute(tx)
                .await?;
        }
        Ok(())
    }
}

pub struct Store {
    prefixes: crate::namespaces::Prefixes,
}
impl Store {
    pub fn new(prefixes: &crate::namespaces::Prefixes) -> Self {
        Self {
            prefixes: prefixes.clone(),
        }
    }

    // Types -----------------------------------------------------------------------------------

    /// Reserves the owner of every type prefix, old ones and the ones in the settings. Part of
    /// `ting-server migrate`.
    pub async fn claim_prefixes(&self, tx: &mut PgConnection) -> anyhow::Result<()> {
        sqlx::query("LOCK TABLE type_namespaces IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as("SELECT ctx,prefix,owner_app FROM type_namespaces UNION SELECT ctx,name,app FROM types UNION SELECT DISTINCT ctx,type,app FROM tings")
            .fetch_all(&mut *tx)
            .await?;
        let mut claims = BTreeMap::<(String, String), String>::new();
        for (ctx, name, owner) in rows {
            // Legacy three-part names still establish immutable prefix ownership.
            let prefix = name
                .split_once('.')
                .map_or(name.as_str(), |(prefix, _)| prefix);
            anyhow::ensure!(
                v::app_id(prefix) && v::app_id(&owner),
                "Stored type namespace identity is invalid"
            );
            anyhow::ensure!(
                self.prefixes.owner(prefix) == owner,
                "Type prefix {prefix} is already owned by {owner}; aliases cannot transfer existing ownership"
            );
            if let Some(previous) = claims.insert((ctx, prefix.to_owned()), owner.clone()) {
                anyhow::ensure!(
                    previous == owner,
                    "Conflicting stored type namespace owners"
                );
            }
        }
        for (prefix, owner) in self.prefixes.aliases() {
            let key = (ACCOUNTS.to_owned(), prefix.to_owned());
            if let Some(old) = claims.insert(key, owner.to_owned()) {
                anyhow::ensure!(
                    old == owner,
                    "Configured type alias conflicts with existing ownership"
                );
            }
        }
        for ((ctx, prefix), owner) in claims {
            sqlx::query("INSERT INTO type_namespaces(ctx,prefix,owner_app) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                .bind(ctx)
                .bind(prefix)
                .bind(owner)
                .execute(&mut *tx)
                .await?;
        }
        Ok(())
    }
    /// Refuses to serve with prefixes that `ting-server migrate` has not reserved.
    pub async fn check_prefixes(&self, db: &Db) -> anyhow::Result<()> {
        let rows: Vec<(String, String, String)> =
            sqlx::query_as("SELECT ctx,prefix,owner_app FROM type_namespaces")
                .fetch_all(db.pool())
                .await?;
        for (_, prefix, owner) in &rows {
            anyhow::ensure!(
                self.prefixes.owner(prefix) == owner,
                "Type prefix {prefix} is already owned by {owner}; aliases cannot transfer existing ownership"
            );
        }
        for (prefix, owner) in self.prefixes.aliases() {
            anyhow::ensure!(
                rows.iter()
                    .any(|(ctx, p, o)| ctx == ACCOUNTS && p == prefix && o == owner),
                "Type prefix {prefix} is not reserved for {owner} yet. Run `ting-server migrate` first."
            );
        }
        Ok(())
    }
    async fn claim_namespace(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        app: &str,
        typ: &str,
    ) -> Result<()> {
        let prefix = v::type_parts(typ)?.0;
        if self.prefixes.owner(prefix) != app {
            return Err(v_err("The type prefix is not owned by this app."));
        }
        sqlx::query("INSERT INTO type_namespaces(ctx,prefix,owner_app) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(ctx)
            .bind(prefix)
            .bind(app)
            .execute(&mut *tx)
            .await?;
        let owner: String =
            sqlx::query_scalar("SELECT owner_app FROM type_namespaces WHERE ctx=$1 AND prefix=$2")
                .bind(ctx)
                .bind(prefix)
                .fetch_one(tx)
                .await?;
        if owner != app {
            return Err(conflict(
                "type_prefix_owned",
                "This type prefix is already owned by another app.",
            ));
        }
        Ok(())
    }
    pub async fn register_type(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        app: &str,
        b: &Value,
        update: Option<&str>,
    ) -> Result<(u16, Value)> {
        self.register_type_context(tx, &p.context, app, b, update)
            .await
    }
    pub async fn register_app_type(
        &self,
        tx: &mut PgConnection,
        p: &AppAuthority,
        app: &str,
        b: &Value,
    ) -> Result<(u16, Value)> {
        if app != p.app_id {
            return Err(Error::new(
                403,
                "permission_denied",
                "The app must match the verified proof issuer.",
                "Register notification types only for the issuing app.",
            ));
        }
        self.register_type_context(tx, &p.context, app, b, None)
            .await
    }
    async fn register_type_context(
        &self,
        tx: &mut PgConnection,
        context: &str,
        app: &str,
        b: &Value,
        update: Option<&str>,
    ) -> Result<(u16, Value)> {
        v::fields(
            b,
            if update.is_some() {
                &["description", "schema"]
            } else {
                &["type", "description", "schema"]
            },
            if update.is_some() {
                &[]
            } else {
                &["type", "description", "schema"]
            },
        )?;
        if update.is_some() && b.as_object().is_none_or(|m| m.is_empty()) {
            return Err(v_err("Supply description or schema."));
        }
        let typ = match update {
            Some(typ) => typ,
            None => v::string(b, "type", 255)?,
        };
        if !self.prefixes.owns(app, typ)? {
            return Err(v_err("The type must belong to the app in the URL."));
        }
        if b.get("description").is_some() {
            v::text(b, "description", 1000)?;
        }
        if let Some(schema) = b.get("schema") {
            v::schema(schema)?;
        }
        db::lock_key(tx, &["types", context, app]).await?;
        self.claim_namespace(tx, context, app, typ).await?;
        let old: Option<(String, String, String)> = sqlx::query_as("SELECT t.app,t.description,COALESCE(s.schema,'{}') FROM types t LEFT JOIN type_schemas s ON s.ctx=t.ctx AND s.name=t.name WHERE t.ctx=$1 AND t.name=$2")
            .bind(context)
            .bind(typ)
            .fetch_optional(&mut *tx)
            .await?;
        if old.as_ref().is_some_and(|(owner, _, _)| owner != app) {
            return Err(conflict(
                "type_prefix_owned",
                "This type already belongs to another app.",
            ));
        }
        if update.is_some() && old.is_none() {
            return Err(Error::not_found());
        }
        let description = b
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| old.as_ref().map(|r| r.1.clone()))
            .unwrap();
        let schema = b
            .get("schema")
            .cloned()
            .unwrap_or(decode(old.as_ref().map_or("{}", |r| &r.2))?);
        let status = if update.is_some() {
            200
        } else if let Some((_, old_description, old_schema)) = &old {
            if old_description != &description || decode(old_schema)? != schema {
                return Err(conflict(
                    "type_exists",
                    "This type already has a different definition. Use PATCH to update it.",
                ));
            }
            200
        } else {
            201
        };
        sqlx::query("INSERT INTO types(ctx,app,name,description) VALUES($1,$2,$3,$4) ON CONFLICT(ctx,name) DO UPDATE SET app=excluded.app,description=excluded.description")
            .bind(context)
            .bind(app)
            .bind(typ)
            .bind(&description)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO type_schemas(ctx,name,schema) VALUES($1,$2,$3) ON CONFLICT(ctx,name) DO UPDATE SET schema=excluded.schema")
            .bind(context)
            .bind(typ)
            .bind(schema.to_string())
            .execute(tx)
            .await?;
        Ok((
            status,
            json!({"type":typ,"description":description,"schema":schema,"defaults":{"carbon":"allowed","silicon":"allowed"}}),
        ))
    }
    pub async fn types_for_app(&self, tx: &mut PgConnection, app: &str) -> Result<Vec<Value>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as("SELECT t.name,t.description,COALESCE(s.schema,'{}') FROM types t LEFT JOIN type_schemas s ON s.ctx=t.ctx AND s.name=t.name WHERE t.ctx='accounts' AND t.app=$1 ORDER BY t.name")
            .bind(app)
            .fetch_all(tx)
            .await?;
        rows.into_iter().map(|(typ,description,schema)|Ok(json!({"type":typ,"description":description,"schema":decode(&schema)?,"defaults":{"carbon":"allowed","silicon":"allowed"}}))).collect()
    }

    // Subscriptions ---------------------------------------------------------------------------

    async fn required_delivery_enabled(
        tx: &mut PgConnection,
        ctx: &str,
        app: &str,
        recipient: &str,
    ) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM preferences WHERE ctx=$1 AND app=$2 AND recipient=$3 AND scope='delivery:required' AND enabled)")
            .bind(ctx)
            .bind(app)
            .bind(recipient)
            .fetch_one(tx)
            .await?)
    }
    pub async fn subscribe_app(
        &self,
        tx: &mut PgConnection,
        p: &Proof,
        b: &Value,
    ) -> Result<(u16, Value)> {
        v::fields(b, &["app_id", "for"], &["app_id"])?;
        if v::string(b, "app_id", 255)? != p.app_id
            || b.get("for")
                .is_some_and(|f| f.as_str() != Some(&p.actor_id))
        {
            return Err(Error::new(
                403,
                "permission_denied",
                "The registration must match the verified issuing app and actor.",
                "Obtain the recipient's consent through Silicon Accounts User verification.",
            ));
        }
        db::lock_recipients(tx, &p.context, &[&p.actor_id]).await?;
        let old: Option<(String, bool, bool)> = sqlx::query_as("SELECT id,active,off_by_recipient FROM grants WHERE ctx=$1 AND app=$2 AND recipient=$3")
            .bind(&p.context)
            .bind(&p.app_id)
            .bind(&p.actor_id)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some((sid, _, true)) = old {
            // They switched this app off. It stays off, whatever the app sends.
            return Ok((
                200,
                json!({"id":sid,"app_id":p.app_id,"for":p.actor_id,"active":false,"required_delivery":false}),
            ));
        }
        let (sid, status) = if let Some((sid, active, _)) = old {
            sqlx::query("UPDATE grants SET active=true WHERE id=$1")
                .bind(&sid)
                .execute(&mut *tx)
                .await?;
            (sid, if active { 200 } else { 201 })
        } else {
            let sid = id("sub");
            sqlx::query("INSERT INTO grants(id,ctx,app,recipient,active) VALUES($1,$2,$3,$4,true)")
                .bind(&sid)
                .bind(&p.context)
                .bind(&p.app_id)
                .bind(&p.actor_id)
                .execute(&mut *tx)
                .await?;
            (sid, 201)
        };
        let required =
            Self::required_delivery_enabled(tx, &p.context, &p.app_id, &p.actor_id).await?;
        Ok((
            status,
            json!({"id":sid,"app_id":p.app_id,"for":p.actor_id,"active":true,"required_delivery":required}),
        ))
    }
    pub async fn grants(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        recipient: Option<&str>,
        app: Option<&str>,
    ) -> Result<Vec<Value>> {
        let rows: Vec<(String, String, String, bool, bool)> = sqlx::query_as("SELECT g.id,g.app,g.recipient,g.active,g.active AND COALESCE(p.enabled,false) FROM grants g LEFT JOIN preferences p ON p.ctx=g.ctx AND p.app=g.app AND p.recipient=g.recipient AND p.scope='delivery:required' WHERE g.ctx=$1 AND ($2::text IS NULL OR g.recipient=$2) AND ($3::text IS NULL OR g.app=$3) ORDER BY g.id")
            .bind(ctx)
            .bind(recipient)
            .bind(app)
            // Planned anew each time, because an absent filter needs another plan.
            .persistent(false)
            .fetch_all(tx)
            .await?;
        Ok(rows.into_iter().map(|(id,app,recipient,active,required)|json!({"id":id,"app_id":app,"for":recipient,"active":active,"required_delivery":required})).collect())
    }
    pub async fn required_delivery(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        sid: &str,
        enabled: Option<bool>,
    ) -> Result<Value> {
        if enabled.is_some() {
            db::lock_recipients(tx, &p.context, &[&p.id]).await?;
        }
        let grant: Option<(String, bool)> =
            sqlx::query_as("SELECT app,active FROM grants WHERE ctx=$1 AND id=$2 AND recipient=$3")
                .bind(&p.context)
                .bind(sid)
                .bind(&p.id)
                .fetch_optional(&mut *tx)
                .await?;
        let (app, active) = grant.ok_or_else(Error::not_found)?;
        if enabled == Some(true) && !active {
            return Err(Error::new(
                403,
                "recipient_not_registered",
                "Required delivery needs an active recipient registration.",
                "Register through Silicon Accounts User verification, then explicitly enable required delivery.",
            ));
        }
        if let Some(enabled) = enabled {
            sqlx::query(if enabled {
                "INSERT INTO preferences(ctx,recipient,app,scope,enabled) VALUES($1,$2,$3,'delivery:required',true) ON CONFLICT(ctx,recipient,app,scope) DO UPDATE SET enabled=true"
            } else {
                "DELETE FROM preferences WHERE ctx=$1 AND recipient=$2 AND app=$3 AND scope='delivery:required'"
            })
            .bind(&p.context)
            .bind(&p.id)
            .bind(&app)
            .execute(&mut *tx)
            .await?;
        }
        let required =
            active && Self::required_delivery_enabled(tx, &p.context, &app, &p.id).await?;
        Ok(json!({"id":sid,"app_id":app,"for":p.id,"enabled":required}))
    }
    /// The recipient switches an app on again.
    pub async fn allow(&self, tx: &mut PgConnection, p: &Principal, sid: &str) -> Result<Value> {
        db::lock_recipients(tx, &p.context, &[&p.id]).await?;
        let app: Option<String> = sqlx::query_scalar("UPDATE grants SET active=true,off_by_recipient=false WHERE ctx=$1 AND id=$2 AND recipient=$3 RETURNING app")
            .bind(&p.context)
            .bind(sid)
            .bind(&p.id)
            .fetch_optional(&mut *tx)
            .await?;
        let app = app.ok_or_else(Error::not_found)?;
        let required = Self::required_delivery_enabled(tx, &p.context, &app, &p.id).await?;
        Ok(json!({"id":sid,"app_id":app,"for":p.id,"active":true,"required_delivery":required}))
    }
    /// Ends a subscription. If the recipient does it, only they can start it again.
    pub async fn revoke(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        sid: &str,
        recipient: Option<&str>,
        app: Option<&str>,
    ) -> Result<(Value, String)> {
        let grant: Option<(String, String)> = sqlx::query_as("SELECT recipient,app FROM grants WHERE ctx=$1 AND id=$2 AND ($3::text IS NULL OR recipient=$3) AND ($4::text IS NULL OR app=$4)")
            .bind(ctx)
            .bind(sid)
            .bind(recipient)
            .bind(app)
            .fetch_optional(&mut *tx)
            .await?;
        let (owner, app) = grant.ok_or_else(Error::not_found)?;
        db::lock_recipients(tx, ctx, &[&owner]).await?;
        sqlx::query(
            "UPDATE grants SET active=false,off_by_recipient=off_by_recipient OR $2 WHERE id=$1",
        )
        .bind(sid)
        .bind(recipient.is_some())
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM preferences WHERE ctx=$1 AND recipient=$2 AND app=$3 AND scope='delivery:required'")
            .bind(ctx)
            .bind(&owner)
            .bind(app)
            .execute(tx)
            .await?;
        Ok((
            json!({"id":sid,"active":false,"required_delivery":false}),
            owner,
        ))
    }

    // Tings -----------------------------------------------------------------------------------

    /// The saved answer to a request with this key, and the fingerprint of that request.
    async fn answered(
        tx: &mut PgConnection,
        ctx: &str,
        owner: &str,
        kind: &str,
        key: &str,
    ) -> Result<Option<(String, String)>> {
        Ok(sqlx::query_as(concat!("SELECT fingerprint,response FROM keys WHERE ctx=$1 AND owner=$2 AND kind=$3 AND key=$4 AND expires>", epoch!()))
            .bind(ctx)
            .bind(owner)
            .bind(kind)
            .bind(key)
            .fetch_optional(tx)
            .await?)
    }
    /// Saves the answer for 14 days.
    async fn answer(
        tx: &mut PgConnection,
        (ctx, owner, kind, key): (&str, &str, &str, &str),
        fingerprint: &str,
        response: &Value,
    ) -> Result<()> {
        sqlx::query(concat!("INSERT INTO keys(ctx,owner,kind,key,fingerprint,response,expires) VALUES($1,$2,$3,$4,$5,$6,", epoch!(), "+$7) ON CONFLICT(ctx,owner,kind,key) DO UPDATE SET fingerprint=excluded.fingerprint,response=excluded.response,expires=excluded.expires"))
            .bind(ctx)
            .bind(owner)
            .bind(kind)
            .bind(key)
            .bind(fingerprint)
            .bind(response.to_string())
            .bind(FORTNIGHT)
            .execute(tx)
            .await?;
        Ok(())
    }
    /// Who signed in on these sessions.
    async fn session_owners(
        tx: &mut PgConnection,
        ctx: &str,
        sessions: &[&str],
    ) -> Result<HashMap<String, Vec<String>>> {
        let mut owners = HashMap::<String, Vec<String>>::new();
        if sessions.is_empty() {
            return Ok(owners);
        }
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT receiver,recipient FROM receiver_accounts WHERE ctx=$1 AND receiver=ANY($2) ORDER BY 1,2")
            .bind(ctx)
            .bind(sessions)
            .fetch_all(tx)
            .await?;
        for (session, owner) in rows {
            owners.entry(session).or_default().push(owner);
        }
        Ok(owners)
    }
    /// The live connections of each recipient.
    async fn receivers_of(
        tx: &mut PgConnection,
        ctx: &str,
        recipients: &[&str],
    ) -> Result<HashMap<String, Vec<String>>> {
        let mut receivers = HashMap::<String, Vec<String>>::new();
        if recipients.is_empty() {
            return Ok(receivers);
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT recipient,receiver FROM receiver_accounts WHERE ctx=$1 AND recipient=ANY($2)
             UNION ALL SELECT r,s.id FROM unnest($2::text[]) r JOIN receiver_sessions s ON s.id=substr(r,9) WHERE starts_with(r,'session:') AND NOT EXISTS(SELECT 1 FROM receiver_accounts a WHERE a.receiver=s.id)
             ORDER BY 1,2",
        )
        .bind(ctx)
        .bind(recipients)
        .fetch_all(tx)
        .await?;
        for (recipient, receiver) in rows {
            receivers.entry(recipient).or_default().push(receiver);
        }
        Ok(receivers)
    }
    /// Accepts one ting, or says why not.
    pub async fn send(
        &self,
        tx: &mut PgConnection,
        p: &AppAuthority,
        b: &Value,
    ) -> Result<(u16, Value)> {
        let mut answers = self.send_many(tx, p, std::slice::from_ref(b)).await?;
        answers.pop().unwrap()
    }
    /// Accepts up to 100 tings of one app with a fixed number of queries. Each has its own answer,
    /// in the same order, and a refused one changes nothing for the others. Tings for the same
    /// recipient arrive in this order.
    pub async fn send_many(
        &self,
        tx: &mut PgConnection,
        p: &AppAuthority,
        tings: &[Value],
    ) -> Result<Vec<Result<(u16, Value)>>> {
        let (ctx, app) = (p.context.as_str(), p.app_id.as_str());
        let drafts: Vec<Result<Draft>> = tings.iter().map(|b| self.draft(app, b)).collect();
        let good = || drafts.iter().filter_map(|draft| draft.as_ref().ok());

        let keys: Vec<&str> = good().map(|draft| draft.key).collect();
        db::lock_keys(tx, &["send", ctx, app], &keys).await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(concat!("SELECT key,fingerprint,response FROM keys WHERE ctx=$1 AND owner=$2 AND kind='send' AND key=ANY($3) AND expires>", epoch!()))
            .bind(ctx)
            .bind(app)
            .bind(&keys)
            .fetch_all(&mut *tx)
            .await?;
        let mut answered = HashMap::new();
        for (key, fingerprint, response) in rows {
            answered.insert(key, (fingerprint, decode(&response)?));
        }

        // Who gets it. A session that nobody signed in to is a recipient itself.
        let new = |draft: &&Draft| !answered.contains_key(draft.key);
        let types: Vec<&str> = good().filter(new).map(|draft| draft.typ).collect();
        let sessions: Vec<&str> = good()
            .filter(new)
            .filter(|draft| draft.to.is_none())
            .filter_map(|draft| draft.target)
            .collect();
        let owners = Self::session_owners(tx, ctx, &sessions).await?;
        let recipient = |draft: &Draft| -> Result<String> {
            match (draft.to, draft.target) {
                (Some(to), _) => Ok(to.to_owned()),
                (None, session) => {
                    let session = session.unwrap_or_default();
                    match owners.get(session).map(Vec::as_slice) {
                        None | Some([]) => Ok(anonymous(session)),
                        Some([owner]) => Ok(owner.clone()),
                        _ => Err(v_err(
                            "for is required when a session has more than one identity.",
                        )),
                    }
                }
            }
        };
        let mut schemas = HashMap::new();
        if !types.is_empty() {
            let rows: Vec<(String, String)> = sqlx::query_as("SELECT t.name,COALESCE(s.schema,'{}') FROM types t LEFT JOIN type_schemas s ON s.ctx=t.ctx AND s.name=t.name WHERE t.ctx=$1 AND t.app=$2 AND t.name=ANY($3)")
                .bind(ctx)
                .bind(app)
                .bind(&types)
                .fetch_all(&mut *tx)
                .await?;
            for (name, schema) in rows {
                // A broken one is a problem only for the tings that use it.
                let schema = decode(&schema).and_then(|schema| v::schema(&schema));
                schemas.insert(name, schema);
            }
        }

        // From here on nobody else changes anything for these recipients.
        let mut counts = BTreeMap::<String, i64>::new();
        for recipient in good().filter(new).filter_map(|draft| recipient(draft).ok()) {
            *counts.entry(recipient).or_default() += 1;
        }
        let mut times = db::next_times(tx, ctx, app, &counts).await?;
        if Self::session_owners(tx, ctx, &sessions).await? != owners {
            // A session got an account, or lost it, before the recipient was locked.
            return Err(Error::again());
        }
        let recipients: Vec<&str> = counts.keys().map(String::as_str).collect();
        let receivers = Self::receivers_of(tx, ctx, &recipients).await?;
        let rules = Rules::load(tx, ctx, recipients.iter().map(|&r| (r, app))).await?;

        let mut accepted = Accepted::default();
        let mut answers = vec![];
        for draft in &drafts {
            let draft = match draft {
                Ok(draft) => draft,
                Err(error) => {
                    answers.push(Err(error.clone()));
                    continue;
                }
            };
            if let Some((original, response)) = answered.get(draft.key) {
                answers.push(if *original == draft.fingerprint {
                    Ok((200, response.clone()))
                } else {
                    Err(conflict(
                        "idempotency_conflict",
                        "This key was accepted with different content.",
                    ))
                });
                continue;
            }
            let answer: Result<(u16, Value)> = (|| {
                let schema = schemas.get(draft.typ).ok_or_else(Error::not_found)?;
                let schema = schema.as_ref().map_err(Clone::clone)?;
                if !schema.is_valid(&draft.body["data"]) {
                    return Err(v_err(
                        "data does not match this notification type's schema.",
                    ));
                }
                let recipient = recipient(draft)?;
                // Its own time, even if it is refused: so the order stays the one of the request.
                let created = times.get_mut(&recipient).and_then(VecDeque::pop_front);
                let to: Vec<&String> = receivers
                    .get(&recipient)
                    .into_iter()
                    .flatten()
                    .filter(|receiver| draft.target.is_none_or(|target| target == *receiver))
                    .collect();
                if draft.target.is_some() && to.is_empty() {
                    return Err(Error::new(
                        409,
                        "session_gone",
                        "The target session is inactive or does not belong to the recipient.",
                        "Use an active session for this recipient.",
                    ));
                }
                let off = rules.off.contains(&(recipient.clone(), app.to_owned()));
                let created = created
                    .filter(|_| off || rules.subscribed(&recipient, app))
                    .ok_or_else(|| {
                        Error::new(
                            403,
                            "recipient_not_registered",
                            "The app does not have permission to notify this recipient.",
                            "The recipient must subscribe; anonymous sessions register app_ids over WebSocket.",
                        )
                    })?;
                if off {
                    // Like every other block, so that apps neither try again nor register again.
                    return Ok(accepted.add(draft, recipient, to, created, "blocked"));
                }
                if draft.required && !rules.required(&recipient, app) {
                    return Err(Error::new(
                        403,
                        "required_delivery_not_enabled",
                        "The recipient has not enabled required delivery for this app.",
                        "The recipient must explicitly enable required delivery on their subscription.",
                    ));
                }
                let mode = rules.mode(&recipient, app, draft.typ, draft.sender)?;
                Ok(accepted.add(draft, recipient, to, created, mode))
            })();
            if let Ok((_, response)) = &answer {
                answered.insert(
                    draft.key.to_owned(),
                    (draft.fingerprint.clone(), response.clone()),
                );
            }
            answers.push(answer);
        }
        accepted.store(tx, ctx, app).await?;
        Ok(answers)
    }
    /// Checks everything about a ting that needs no database.
    fn draft<'a>(&self, app: &str, b: &'a Value) -> Result<Draft<'a>> {
        v::fields(
            b,
            &[
                "type",
                "data",
                "metadata",
                "for",
                "from",
                "session_id",
                "key",
                "delivery",
            ],
            &["type", "data", "key"],
        )?;
        let typ = v::string(b, "type", 255)?;
        if !self.prefixes.owns(app, typ)? {
            return Err(Error::new(
                403,
                "permission_denied",
                "The type does not belong to the verified app.",
                "Use a type registered to the issuing app.",
            ));
        }
        let key = v::string(b, "key", 200)?;
        let optional = |name| b.get(name).map(|_| v::string(b, name, 255)).transpose();
        let target = optional("session_id")?;
        let sender = if b["from"].is_null() {
            None
        } else {
            optional("from")?
        };
        let to = optional("for")?;
        if to.is_none() && target.is_none() {
            return Err(v_err("Supply for, session_id, or both."));
        }
        let required = match b.get("delivery") {
            None => false,
            Some(Value::String(mode)) if mode == "required" => true,
            _ => return Err(v_err("delivery must be 'required' when specified.")),
        };
        if !b["data"].is_object() || b.get("metadata").is_some_and(|x| !x.is_object()) {
            return Err(v_err("data and metadata must be JSON objects."));
        }
        let mut normalized = b.clone();
        if normalized.get("metadata").is_none() {
            normalized["metadata"] = json!({});
        }
        Ok(Draft {
            body: b,
            typ,
            key,
            to,
            target,
            sender,
            required,
            fingerprint: hex::encode(Sha256::digest(serde_json::to_vec(&normalized)?)),
            metadata: normalized["metadata"].take(),
        })
    }
    pub async fn tings(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        recipient: Option<&str>,
        app: Option<&str>,
        f: &Value,
    ) -> Result<Vec<Value>> {
        v::filters(f)?;
        let limit = f["limit"].as_u64().unwrap_or(50) as i64;
        // The first page shows the newest tings, whatever any clock says. Its newest one is the
        // boundary of the next pages.
        let (last, boundary) = if let Some(cursor) = f["cursor"].as_str() {
            let row: Option<(String, String)> = sqlx::query_as(concat!(
                "SELECT position,boundary FROM cursors WHERE id=$1 AND expires>",
                epoch!()
            ))
            .bind(cursor)
            .fetch_optional(&mut *tx)
            .await?;
            let (position, boundary) = row.ok_or_else(cursor_err)?;
            (
                Some(serde_json::from_str::<Vec<String>>(&position).map_err(|_| cursor_err())?),
                Some(boundary),
            )
        } else {
            (None, None)
        };
        let last_created = last.as_ref().and_then(|p| p.first()).map(String::as_str);
        let last_id = last.as_ref().and_then(|p| p.get(1)).map(String::as_str);
        let rows: Vec<(String, bool, String, String, bool)> = sqlx::query_as(concat!(
            "SELECT t.body,t.read,t.type,t.recipient,t.silent FROM tings t WHERE t.ctx=$1
          AND ($2::text IS NULL OR t.recipient=$2) AND ($3::text IS NULL OR t.app=$3)
          AND ($4::text IS NULL OR t.type=$4) AND ($5::boolean IS NULL OR t.read=$5) AND ($6::boolean IS NULL OR t.silent=$6)
          AND ($7::text IS NULL OR t.created<=$7) AND ($8::text IS NULL OR (t.created,t.id)<($8,$9))
          AND ",
            visible!(),
            " ORDER BY t.created DESC,t.id DESC LIMIT $10"
        ))
        .bind(ctx)
        .bind(recipient)
        .bind(app)
        .bind(f["type"].as_str())
        .bind(f["read"].as_bool())
        .bind(f["silent"].as_bool())
        .bind(boundary)
        .bind(last_created)
        .bind(last_id)
        .bind(limit + 1)
        // Planned anew each time, because an absent filter needs another plan.
        .persistent(false)
        .fetch_all(tx)
        .await?;
        rows.into_iter()
            .map(|(body, read, typ, recipient, silent)| {
                let mut t = current_body(&body, &typ, &recipient)?;
                t["read"] = read.into();
                t["silent"] = silent.into();
                Ok(t)
            })
            .collect()
    }
    pub async fn ting(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        mid: &str,
        recipient: Option<&str>,
        app: Option<&str>,
    ) -> Result<Value> {
        let row: Option<(String, bool, String, String, bool)> = sqlx::query_as(concat!(
            "SELECT t.body,t.read,t.type,t.recipient,t.silent FROM tings t WHERE t.ctx=$1 AND t.id=$2 AND ($3::text IS NULL OR t.recipient=$3) AND ($4::text IS NULL OR t.app=$4) AND ",
            visible!()
        ))
        .bind(ctx)
        .bind(mid)
        .bind(recipient)
        .bind(app)
        .fetch_optional(tx)
        .await?;
        let (b, read, typ, recipient, silent) = row.ok_or_else(Error::not_found)?;
        let mut b = current_body(&b, &typ, &recipient)?;
        b["read"] = read.into();
        b["silent"] = silent.into();
        Ok(b)
    }
    pub async fn deliveries(&self, tx: &mut PgConnection, mid: &str) -> Result<Vec<Value>> {
        let rows: Vec<(String, bool, bool)> = sqlx::query_as(
            "SELECT hook,delivery,read FROM deliveries WHERE message=$1 ORDER BY hook",
        )
        .bind(mid)
        .fetch_all(tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(hook, delivery, read)| {
                json!({"webhook_id":hook,"delivery_acked":delivery,"read_acked":read})
            })
            .collect())
    }
    pub async fn sent_read(
        &self,
        tx: &mut PgConnection,
        p: &AppAuthority,
        b: &Value,
    ) -> Result<(Value, Vec<(String, bool)>)> {
        let fields = &["app_id", "message_ids", "read", "key"];
        v::fields(b, fields, fields)?;
        if v::string(b, "app_id", 255)? != p.app_id {
            return Err(Error::new(
                403,
                "permission_denied",
                "The app must match the verified proof issuer.",
                "Prepare a request for the issuing app.",
            ));
        }
        let ids = v::ids(b, "message_ids", false)?;
        let read = v::optional_bool(b, "read")?.unwrap();
        let key = v::string(b, "key", 200)?;
        let (ctx, app) = (p.context.as_str(), p.app_id.as_str());
        let mut normalized = b.clone();
        normalized["message_ids"] = json!(ids);
        let fingerprint = hex::encode(Sha256::digest(serde_json::to_vec(&normalized)?));
        db::lock_key(tx, &["sent-read", ctx, app, key]).await?;
        if let Some((original, response)) = Self::answered(tx, ctx, app, "sent-read", key).await? {
            if original != fingerprint {
                return Err(conflict(
                    "idempotency_conflict",
                    "This read-state key was accepted with different content.",
                ));
            }
            // A delayed retry must not overwrite a newer read/unread decision.
            return Ok((decode(&response)?, vec![]));
        }
        let recipients: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT recipient FROM tings WHERE ctx=$1 AND app=$2 AND id=ANY($3)",
        )
        .bind(ctx)
        .bind(app)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        db::lock_recipients(tx, ctx, &recipients).await?;
        let rows: Vec<(String, bool, bool)> = sqlx::query_as(concat!(
            "SELECT t.recipient,t.read,t.created<",
            months_ago!("1"),
            " FROM tings t WHERE t.ctx=$1 AND t.app=$2 AND t.id=ANY($3) AND ",
            visible!()
        ))
        .bind(ctx)
        .bind(app)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        // Validate the entire batch before changing any recipient's state.
        if rows.len() < ids.len() {
            return Err(Error::not_found());
        }
        let mut owners = BTreeMap::<String, bool>::new();
        for (recipient, previous, old) in rows {
            if previous != read {
                *owners.entry(recipient).or_default() |= read && old;
            }
        }
        sqlx::query("UPDATE tings SET read=$1 WHERE id=ANY($2) AND read<>$1")
            .bind(read)
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        let response = json!({"message_ids":ids,"read":read});
        Self::answer(tx, (ctx, app, "sent-read", key), &fingerprint, &response).await?;
        Ok((response, owners.into_iter().collect()))
    }
    pub async fn read(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        ids: &[String],
    ) -> Result<(Value, bool)> {
        db::lock_recipients(tx, &p.context, &[&p.id]).await?;
        let rows: Vec<bool> = sqlx::query_scalar(concat!(
            "SELECT NOT read AND created<",
            months_ago!("1"),
            " FROM tings WHERE id=ANY($1) AND ctx=$2 AND recipient=$3"
        ))
        .bind(ids)
        .bind(&p.context)
        .bind(&p.id)
        .fetch_all(&mut *tx)
        .await?;
        if rows.len() < ids.len() {
            return Err(Error::not_found());
        }
        sqlx::query("UPDATE tings SET read=true WHERE id=ANY($1) AND NOT read")
            .bind(ids)
            .execute(tx)
            .await?;
        Ok((
            json!({"message_ids":ids,"read":true}),
            rows.into_iter().any(|expired| expired),
        ))
    }

    // Preferences and the daily digest --------------------------------------------------------

    pub async fn preferences(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        f: &Value,
    ) -> Result<Vec<Value>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as("SELECT app,scope,mode FROM ting_preferences WHERE ctx=$1 AND recipient=$2 ORDER BY app,scope")
            .bind(&p.context)
            .bind(&p.id)
            .fetch_all(tx)
            .await?;
        let mut out = vec![];
        for (app, scope, mode) in rows {
            let value = json!({"app_id":if app.is_empty(){None}else{Some(app)},"type":scope.strip_prefix("type:"),"service":scope.strip_prefix("service:"),"from":scope.strip_prefix("from:"),"mode":mode,"enabled":mode=="allowed"});
            if ["app_id", "type", "service", "from", "mode"]
                .iter()
                .any(|k| f.get(*k).is_some_and(|x| *x != value[*k]))
            {
                continue;
            }
            out.push(value);
        }
        Ok(out)
    }
    pub async fn preference(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        b: &Value,
        reset: bool,
    ) -> Result<Value> {
        v::preference(b, !reset)?;
        let app = b["app_id"].as_str().unwrap_or("");
        if !reset
            && let Some(typ) = b["type"].as_str()
            && !self.prefixes.owns(app, typ)?
        {
            return Err(v_err("The type must belong to app_id."));
        }
        let scope = if let Some(sender) = b["from"].as_str() {
            format!("from:{sender}")
        } else if let Some(typ) = b["type"].as_str() {
            format!("type:{typ}")
        } else {
            "app".into()
        };
        let mode = b["mode"]
            .as_str()
            .unwrap_or(if b["enabled"].as_bool().unwrap_or(true) {
                "allowed"
            } else {
                "silent"
            });
        let (ctx, owner) = (p.context.as_str(), p.id.as_str());
        db::lock_recipients(tx, ctx, &[owner]).await?;
        if reset {
            // `preferences` may still hold the same rule from before modes existed.
            for sql in [
                "DELETE FROM ting_preferences WHERE ctx=$1 AND recipient=$2 AND app=$3 AND scope=$4",
                "DELETE FROM preferences WHERE ctx=$1 AND recipient=$2 AND app=$3 AND scope=$4",
            ] {
                sqlx::query(sql)
                    .bind(ctx)
                    .bind(owner)
                    .bind(app)
                    .bind(&scope)
                    .execute(&mut *tx)
                    .await?;
            }
        } else {
            sqlx::query("INSERT INTO ting_preferences(ctx,recipient,app,scope,mode) VALUES($1,$2,$3,$4,$5) ON CONFLICT(ctx,recipient,app,scope) DO UPDATE SET mode=excluded.mode")
                .bind(ctx)
                .bind(owner)
                .bind(app)
                .bind(&scope)
                .bind(mode)
                .execute(&mut *tx)
                .await?;
        }
        let pending: Vec<(String, String, String, String)> = sqlx::query_as("SELECT id,app,type,body FROM tings WHERE ctx=$1 AND recipient=$2 AND NOT read AND NOT silent")
            .bind(ctx)
            .bind(owner)
            .fetch_all(&mut *tx)
            .await?;
        let rules = Rules::load(
            tx,
            ctx,
            pending.iter().map(|(_, app, _, _)| (owner, app.as_str())),
        )
        .await?;
        let mut quieted = vec![];
        let mut stopped = vec![];
        for (mid, app, typ, body) in pending {
            let body = decode(&body)?;
            match rules.mode(owner, &app, &typ, body["from"].as_str())? {
                "silent" => {
                    quieted.push(mid.clone());
                    stopped.push(mid);
                }
                "blocked" => stopped.push(mid),
                _ => {}
            }
        }
        if !quieted.is_empty() {
            Self::quiet(tx, ctx, owner, &quieted).await?;
        }
        if !stopped.is_empty() {
            for sql in [
                "DELETE FROM deliveries WHERE message=ANY($1)",
                "DELETE FROM session_deliveries WHERE message=ANY($1)",
            ] {
                sqlx::query(sql).bind(&stopped).execute(&mut *tx).await?;
            }
        }
        Ok(
            json!({"app_id":b["app_id"],"type":b["type"],"from":b["from"],"mode":mode,"reset":reset,"enabled":mode=="allowed"}),
        )
    }
    /// Keeps tings that were not delivered yet for the daily digest.
    async fn quiet(
        tx: &mut PgConnection,
        ctx: &str,
        recipient: &str,
        tings: &[String],
    ) -> Result<()> {
        sqlx::query("UPDATE tings SET silent=true WHERE id=ANY($1) AND NOT silent")
            .bind(tings)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO silent_state(message) SELECT t FROM unnest($1::text[]) t ON CONFLICT DO NOTHING")
            .bind(tings)
            .execute(&mut *tx)
            .await?;
        Self::ensure_schedules(tx, ctx, &[recipient]).await
    }
    /// Gives each recipient without a schedule the usual one. The recipients are locked.
    async fn ensure_schedules(tx: &mut PgConnection, ctx: &str, recipients: &[&str]) -> Result<()> {
        let (missing, now): (Vec<String>, i64) = sqlx::query_as(concat!(
            "SELECT ARRAY(SELECT r FROM unnest($2::text[]) r WHERE NOT EXISTS(SELECT 1 FROM silent_schedules s WHERE s.ctx=$1 AND s.recipient=r)),",
            epoch!()
        ))
        .bind(ctx)
        .bind(recipients)
        .fetch_one(&mut *tx)
        .await?;
        if !missing.is_empty() {
            sqlx::query("INSERT INTO silent_schedules(ctx,recipient,next_at,default_pending) SELECT $1,r,$3,true FROM unnest($2::text[]) r ON CONFLICT DO NOTHING")
                .bind(ctx)
                .bind(missing)
                .bind(next_schedule("09:00", "UTC", now)?)
                .execute(tx)
                .await?;
        }
        Ok(())
    }
    /// Whether `initialize_timezone` has nothing to do. Browsers send their time zone each time.
    pub async fn has_timezone(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        recipient: &str,
        timezone: &str,
    ) -> Result<bool> {
        next_schedule("00:00", timezone, now())?;
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM silent_schedules WHERE ctx=$1 AND recipient=$2 AND NOT default_pending)")
            .bind(ctx)
            .bind(recipient)
            .fetch_one(tx)
            .await?)
    }
    pub async fn initialize_timezone(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        recipient: &str,
        timezone: &str,
    ) -> Result<()> {
        if self.has_timezone(tx, ctx, recipient, timezone).await? {
            return Ok(());
        }
        let now = db::lock_recipients(tx, ctx, &[recipient]).await?;
        let changed = sqlx::query("INSERT INTO silent_schedules(ctx,recipient,time,timezone,next_at,default_pending) VALUES($1,$2,'00:00',$3,$4,false) ON CONFLICT(ctx,recipient) DO UPDATE SET time='00:00',timezone=excluded.timezone,next_at=excluded.next_at,default_pending=false WHERE silent_schedules.default_pending")
            .bind(ctx)
            .bind(recipient)
            .bind(timezone)
            .bind(next_schedule("00:00", timezone, now)?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed > 0 {
            for sql in [
                "DELETE FROM session_deliveries WHERE batch IS NOT NULL AND message IN(SELECT t.id FROM tings t JOIN silent_state s ON s.message=t.id WHERE t.ctx=$1 AND t.recipient=$2 AND NOT s.sent)",
                "DELETE FROM deliveries WHERE digest AND NOT offered AND message IN(SELECT t.id FROM tings t JOIN silent_state s ON s.message=t.id WHERE t.ctx=$1 AND t.recipient=$2 AND NOT s.sent)",
            ] {
                sqlx::query(sql)
                    .bind(ctx)
                    .bind(recipient)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        Ok(())
    }
    pub async fn silent_schedule(&self, tx: &mut PgConnection, p: &Principal) -> Result<Value> {
        const SCHEDULE: &str = "SELECT enabled,time,timezone,next_at FROM silent_schedules WHERE ctx=$1 AND recipient=$2";
        let mut row: Option<(bool, String, String, i64)> = sqlx::query_as(SCHEDULE)
            .bind(&p.context)
            .bind(&p.id)
            .fetch_optional(&mut *tx)
            .await?;
        if row.is_none() {
            db::lock_recipients(tx, &p.context, &[&p.id]).await?;
            Self::ensure_schedules(tx, &p.context, &[&p.id]).await?;
            row = sqlx::query_as(SCHEDULE)
                .bind(&p.context)
                .bind(&p.id)
                .fetch_optional(tx)
                .await?;
        }
        let (enabled, time, timezone, next_at) = row.ok_or_else(Error::again)?;
        Ok(json!({"enabled":enabled,"time":time,"timezone":timezone,"next_at":next_at}))
    }
    pub async fn set_silent_schedule(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        b: &Value,
    ) -> Result<Value> {
        v::fields(b, &["enabled", "time", "timezone"], &[])?;
        if b.as_object().is_none_or(|m| m.is_empty()) {
            return Err(v_err("Supply enabled, time, or timezone."));
        }
        let now = db::lock_recipients(tx, &p.context, &[&p.id]).await?;
        let old = self.silent_schedule(tx, p).await?;
        let enabled = v::optional_bool(b, "enabled")?.unwrap_or(old["enabled"].as_bool().unwrap());
        let time = if b.get("time").is_some() {
            v::string(b, "time", 5)?
        } else {
            old["time"].as_str().unwrap()
        };
        let timezone = if b.get("timezone").is_some() {
            v::string(b, "timezone", 100)?
        } else {
            old["timezone"].as_str().unwrap()
        };
        let next = next_schedule(time, timezone, now)?;
        sqlx::query("UPDATE silent_schedules SET enabled=$1,time=$2,timezone=$3,next_at=$4,default_pending=false WHERE ctx=$5 AND recipient=$6")
            .bind(enabled)
            .bind(time)
            .bind(timezone)
            .bind(next)
            .bind(&p.context)
            .bind(&p.id)
            .execute(&mut *tx)
            .await?;
        for sql in [
            "DELETE FROM session_deliveries WHERE batch IS NOT NULL AND message IN(SELECT id FROM tings WHERE ctx=$1 AND recipient=$2)",
            "DELETE FROM deliveries WHERE digest AND NOT offered AND message IN(SELECT id FROM tings WHERE ctx=$1 AND recipient=$2)",
        ] {
            sqlx::query(sql)
                .bind(&p.context)
                .bind(&p.id)
                .execute(&mut *tx)
                .await?;
        }
        Ok(json!({"enabled":enabled,"time":time,"timezone":timezone,"next_at":next}))
    }
    /// Gives a schedule to recipients whose silent tings came from a time without schedules.
    /// Everything that makes a ting silent today adds the schedule itself.
    pub async fn add_missing_schedules(&self, db: &Db) -> Result<()> {
        let owners: Vec<(String, String)> = sqlx::query_as("SELECT DISTINCT t.ctx,t.recipient FROM tings t JOIN silent_state s ON s.message=t.id JOIN grants g ON g.ctx=t.ctx AND g.app=t.app AND g.recipient=t.recipient AND g.active WHERE NOT s.sent AND NOT t.read AND NOT EXISTS(SELECT 1 FROM silent_schedules schedule WHERE schedule.ctx=t.ctx AND schedule.recipient=t.recipient)")
            .fetch_all(db.pool())
            .await?;
        for (ctx, owner) in &owners {
            transaction!(db, |tx| {
                db::lock_recipients(&mut tx, ctx, &[owner]).await?;
                Self::ensure_schedules(&mut tx, ctx, &[owner]).await
            })?;
        }
        Ok(())
    }
    /// Queues every digest whose time has come, each in its own transaction. `at` is the
    /// database's time unless a test sets it. All copies do this: the one that locks the recipient
    /// first moves `next_at`, and then the schedule is not due any more.
    pub async fn queue_due_digests(&self, db: &Db, at: Option<i64>) -> Result<()> {
        let at = match at {
            Some(at) => at,
            None => {
                sqlx::query_scalar(concat!("SELECT ", epoch!()))
                    .fetch_one(db.pool())
                    .await?
            }
        };
        let due: Vec<(String, String)> = sqlx::query_as("SELECT ctx,recipient FROM silent_schedules WHERE enabled AND next_at<=$1 ORDER BY next_at LIMIT 1000")
            .bind(at)
            .fetch_all(db.pool())
            .await?;
        for (ctx, owner) in &due {
            let queued: Result<()> =
                transaction!(db, |tx| self.queue_digest(&mut tx, ctx, owner, at).await);
            // One schedule that cannot be used must not stop the others.
            if let Err(error) = queued {
                tracing::error!(error=%error,"silent digest scheduling failed");
            }
        }
        Ok(())
    }
    async fn queue_digest(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        owner: &str,
        at: i64,
    ) -> Result<()> {
        if !db::try_lock_key(tx, &["digest", ctx, owner]).await? {
            return Ok(());
        }
        db::lock_recipients(tx, ctx, &[owner]).await?;
        let schedule: Option<(String, String)> = sqlx::query_as("SELECT time,timezone FROM silent_schedules WHERE ctx=$1 AND recipient=$2 AND enabled AND next_at<=$3")
            .bind(ctx)
            .bind(owner)
            .bind(at)
            .fetch_optional(&mut *tx)
            .await?;
        let Some((time, timezone)) = schedule else {
            return Ok(());
        };
        sqlx::query("UPDATE silent_schedules SET next_at=$1 WHERE ctx=$2 AND recipient=$3")
            .bind(next_schedule(&time, &timezone, at)?)
            .bind(ctx)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let receivers = Self::receivers_of(tx, ctx, &[owner])
            .await?
            .remove(owner)
            .unwrap_or_default();
        if receivers.is_empty() {
            return Ok(());
        }
        let pending: Vec<(String, String, String, String, Option<String>)> = sqlx::query_as("SELECT t.id,t.app,t.type,t.body,t.session_id FROM tings t JOIN silent_state s ON s.message=t.id WHERE t.ctx=$1 AND t.recipient=$2 AND NOT t.read AND NOT s.sent ORDER BY t.created,t.id")
            .bind(ctx)
            .bind(owner)
            .fetch_all(&mut *tx)
            .await?;
        let rules = Rules::load(
            tx,
            ctx,
            pending
                .iter()
                .map(|(_, app, _, _, _)| (owner, app.as_str())),
        )
        .await?;
        let batch = id("digest");
        let (mut to, mut tings) = (vec![], vec![]);
        for (mid, app, typ, body, target) in &pending {
            let body = decode(body)?;
            if !rules.subscribed(owner, app)
                || rules.mode(owner, app, typ, body["from"].as_str())? == "blocked"
            {
                continue;
            }
            for receiver in &receivers {
                if target.as_ref().is_none_or(|target| target == receiver) {
                    to.push(receiver.as_str());
                    tings.push(mid.as_str());
                }
            }
        }
        sqlx::query("INSERT INTO session_deliveries(receiver,message,batch) SELECT r,m,$3 FROM unnest($1::text[],$2::text[]) u(r,m) ON CONFLICT DO NOTHING")
            .bind(&to)
            .bind(&tings)
            .bind(batch)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO deliveries(hook,message,digest) SELECT h.id,u.m,true FROM unnest($1::text[],$2::text[]) u(r,m) JOIN hooks h ON h.receiver=u.r WHERE h.ctx=$3 AND h.recipient=$4 AND h.state='connected' ON CONFLICT DO NOTHING")
            .bind(&to)
            .bind(&tings)
            .bind(ctx)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        if !tings.is_empty() {
            db::wake(tx, &receivers).await?;
        }
        Ok(())
    }

    // Live connections ------------------------------------------------------------------------

    pub async fn create_receiver_session(
        &self,
        tx: &mut PgConnection,
        copy: &str,
        receiver: &str,
    ) -> Result<()> {
        let created = sqlx::query(concat!(
            "INSERT INTO receiver_sessions(id,created,copy) SELECT $1,",
            stamp!("clock_timestamp()"),
            ",id FROM copies WHERE id=$2"
        ))
        .bind(receiver)
        .bind(copy)
        .execute(tx)
        .await?
        .rows_affected();
        if created == 0 {
            // Another copy gave this one up. It is about to start again with a new ID.
            return Err(Error::unavailable("This server is reconnecting."));
        }
        Ok(())
    }
    pub async fn attach_receiver_session(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
        p: &Principal,
    ) -> Result<()> {
        let anonymous = anonymous(receiver);
        db::lock_recipients(tx, &p.context, &[&anonymous, &p.id]).await?;
        sqlx::query("DELETE FROM session_deliveries WHERE receiver=$1 AND message IN(SELECT id FROM tings WHERE ctx=$2 AND recipient=$3)")
            .bind(receiver)
            .bind(&p.context)
            .bind(&anonymous)
            .execute(&mut *tx)
            .await?;
        for sql in [
            "DELETE FROM grants WHERE ctx=$1 AND recipient=$2",
            "DELETE FROM silent_schedules WHERE ctx=$1 AND recipient=$2",
        ] {
            sqlx::query(sql)
                .bind(&p.context)
                .bind(&anonymous)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO receiver_accounts(receiver,ctx,recipient,auth_session) VALUES($1,$2,$3,$4) ON CONFLICT(receiver,ctx,recipient) DO UPDATE SET auth_session=excluded.auth_session")
            .bind(receiver)
            .bind(&p.context)
            .bind(&p.id)
            .bind(&p.session)
            .execute(tx)
            .await?;
        Ok(())
    }
    /// The accounts and sign-ins that this receiver uses, for itself or for its hooks.
    pub async fn receiver_sign_ins(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
    ) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as("SELECT recipient,auth_session FROM receiver_accounts WHERE receiver=$1 UNION SELECT recipient,session FROM hooks WHERE receiver=$1 AND session IS NOT NULL ORDER BY 1,2")
            .bind(receiver)
            .fetch_all(tx)
            .await?)
    }
    /// Locks everybody whose tings this receiver can get, and returns their sign-ins.
    pub async fn lock_receiver(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
    ) -> Result<Vec<(String, String)>> {
        let before = self.receiver_sign_ins(tx, receiver).await?;
        let anonymous = [anonymous(receiver)];
        let recipients: Vec<&String> = if before.is_empty() {
            anonymous.iter().collect()
        } else {
            before.iter().map(|(recipient, _)| recipient).collect()
        };
        db::lock_recipients(tx, ACCOUNTS, &recipients).await?;
        let sign_ins = self.receiver_sign_ins(tx, receiver).await?;
        if sign_ins.is_empty() != before.is_empty()
            || sign_ins
                .iter()
                .any(|(recipient, _)| !recipients.contains(&recipient))
        {
            return Err(Error::again());
        }
        Ok(sign_ins)
    }
    /// Ends the use of a sign-in: hooks stop, tings of its account no longer go to its receivers,
    /// and their connections are told why. `only` limits this to one receiver.
    pub async fn end_session(
        &self,
        tx: &mut PgConnection,
        session: &str,
        only: Option<&str>,
        reason: &str,
    ) -> Result<()> {
        const USES: &str = "SELECT ctx,recipient,receiver FROM receiver_accounts WHERE auth_session=$1 AND ($2::text IS NULL OR receiver=$2) UNION SELECT ctx,recipient,receiver FROM hooks WHERE session=$1 AND receiver IS NOT NULL AND ($2::text IS NULL OR receiver=$2) ORDER BY 1,2,3";
        let uses: Vec<(String, String, String)> = sqlx::query_as(USES)
            .bind(session)
            .bind(only)
            .fetch_all(&mut *tx)
            .await?;
        let mut contexts = BTreeMap::<&str, Vec<&str>>::new();
        for (ctx, recipient, _) in &uses {
            contexts.entry(ctx).or_default().push(recipient);
        }
        for (ctx, recipients) in contexts {
            db::lock_recipients(tx, ctx, &recipients).await?;
        }
        let uses: Vec<(String, String, String)> = sqlx::query_as(USES)
            .bind(session)
            .bind(only)
            .fetch_all(&mut *tx)
            .await?;
        if uses.is_empty() {
            return Ok(());
        }
        let hooks: Vec<(String, String)> = sqlx::query_as("SELECT receiver,id FROM hooks WHERE session=$1 AND state='connected' AND receiver IS NOT NULL AND ($2::text IS NULL OR receiver=$2) ORDER BY receiver,id")
            .bind(session)
            .bind(only)
            .fetch_all(&mut *tx)
            .await?;
        Self::release_hooks(tx, &hooks, "disconnected").await?;
        Self::pause(tx, &hooks, reason).await?;
        sqlx::query("DELETE FROM session_deliveries d USING receiver_accounts a,tings t WHERE a.auth_session=$1 AND ($2::text IS NULL OR a.receiver=$2) AND d.receiver=a.receiver AND t.id=d.message AND t.ctx=a.ctx AND t.recipient=a.recipient")
            .bind(session)
            .bind(only)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM receiver_accounts WHERE auth_session=$1 AND ($2::text IS NULL OR receiver=$2)")
            .bind(session)
            .bind(only)
            .execute(&mut *tx)
            .await?;
        let mut receivers: Vec<String> =
            uses.into_iter().map(|(_, _, receiver)| receiver).collect();
        receivers.sort_unstable();
        receivers.dedup();
        // The connection itself knows whether it watches the inbox with this sign-in.
        let ended = json!({"op":SIGNED_OUT,"session":session,"reason":reason}).to_string();
        let events = receivers
            .into_iter()
            .map(|receiver| (receiver, ended.clone()))
            .collect();
        Self::tell(tx, events).await
    }
    /// Stores messages for connections of any copy, in this order, and wakes them.
    async fn tell(tx: &mut PgConnection, events: Vec<(String, String)>) -> Result<()> {
        let (receivers, values): (Vec<String>, Vec<String>) = events.into_iter().unzip();
        sqlx::query("INSERT INTO receiver_events(receiver,value) SELECT s.id,u.v FROM unnest($1::text[],$2::text[]) WITH ORDINALITY u(r,v,n) JOIN receiver_sessions s ON s.id=u.r ORDER BY u.n")
            .bind(&receivers)
            .bind(&values)
            .execute(&mut *tx)
            .await?;
        db::wake(tx, &receivers).await
    }
    /// Tells the receivers that these hooks (receiver, hook) stopped.
    pub async fn pause(
        tx: &mut PgConnection,
        hooks: &[(String, String)],
        reason: &str,
    ) -> Result<()> {
        let mut grouped = BTreeMap::<&String, Vec<&String>>::new();
        for (receiver, hook) in hooks {
            grouped.entry(receiver).or_default().push(hook);
        }
        let events: Vec<_> = grouped
            .into_iter()
            .flat_map(|(receiver, hooks)| {
                hooks
                    .chunks(100)
                    .map(|chunk| {
                        let value = json!({"op":"paused","webhook_ids":chunk,"reason":reason});
                        (receiver.clone(), value.to_string())
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        if events.is_empty() {
            return Ok(());
        }
        Self::tell(tx, events).await
    }
    /// The oldest messages that `tell` stored for this receiver.
    pub async fn events(&self, tx: &mut PgConnection, receiver: &str) -> Result<Vec<(i64, Value)>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id,value FROM receiver_events WHERE receiver=$1 ORDER BY id LIMIT 100",
        )
        .bind(receiver)
        .fetch_all(tx)
        .await?;
        rows.into_iter()
            .map(|(id, value)| Ok((id, decode(&value)?)))
            .collect()
    }
    /// Takes what a connection has received off its list.
    pub async fn written(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
        written: &Written,
    ) -> Result<()> {
        if !written.events.is_empty() {
            sqlx::query("DELETE FROM receiver_events WHERE receiver=$1 AND id=ANY($2)")
                .bind(receiver)
                .bind(&written.events)
                .execute(&mut *tx)
                .await?;
        }
        if !written.tings.is_empty() {
            db::lock_recipients(tx, ACCOUNTS, &written.recipients).await?;
            if written.digest {
                // If this copy was stuck, others gave up the connection long ago. Then nobody knows
                // whether the digest arrived, so it stays open.
                let here: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM receiver_sessions WHERE id=$1)",
                )
                .bind(receiver)
                .fetch_one(&mut *tx)
                .await?;
                if here {
                    Self::digest_sent(tx, &written.tings).await?;
                }
            }
            sqlx::query("DELETE FROM session_deliveries WHERE receiver=$1 AND message=ANY($2)")
                .bind(receiver)
                .bind(&written.tings)
                .execute(tx)
                .await?;
        }
        Ok(())
    }
    async fn digest_sent(tx: &mut PgConnection, tings: &[String]) -> Result<()> {
        sqlx::query("UPDATE silent_state SET sent=true WHERE message=ANY($1) AND NOT sent")
            .bind(tings)
            .execute(tx)
            .await?;
        Ok(())
    }
    /// Frees a receiver whose connection ended: its hooks are disconnected, and their open tings
    /// can be offered to the next receiver.
    pub async fn free_receiver(&self, tx: &mut PgConnection, receiver: &str) -> Result<()> {
        let anonymous = anonymous(receiver);
        let sign_ins = self.receiver_sign_ins(tx, receiver).await?;
        let mut recipients: Vec<&String> = sign_ins.iter().map(|(owner, _)| owner).collect();
        recipients.push(&anonymous);
        db::lock_recipients(tx, ACCOUNTS, &recipients).await?;
        let now = self.receiver_sign_ins(tx, receiver).await?;
        if now.iter().any(|(owner, _)| !recipients.contains(&owner)) {
            return Err(Error::again());
        }
        sqlx::query("UPDATE deliveries SET delivery=false,offer_receiver=NULL,last_offer=0 WHERE hook IN(SELECT id FROM hooks WHERE receiver=$1) AND NOT read AND (delivery OR offer_receiver IS NOT NULL OR last_offer<>0)")
            .bind(receiver)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE hooks SET receiver=NULL,session=NULL,state=CASE WHEN state='connected' THEN 'disconnected' ELSE state END WHERE receiver=$1")
            .bind(receiver)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM receiver_sessions WHERE id=$1")
            .bind(receiver)
            .execute(&mut *tx)
            .await?;
        for sql in [
            "DELETE FROM grants WHERE ctx='accounts' AND recipient=$1",
            "DELETE FROM ting_preferences WHERE ctx='accounts' AND recipient=$1",
            "DELETE FROM silent_schedules WHERE ctx='accounts' AND recipient=$1",
            "DELETE FROM recipients WHERE ctx='accounts' AND recipient=$1",
        ] {
            sqlx::query(sql).bind(&anonymous).execute(&mut *tx).await?;
        }
        Ok(())
    }
    pub async fn receiver_sessions(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
    ) -> Result<Vec<Value>> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT s.id,s.created FROM receiver_sessions s JOIN receiver_accounts a ON a.receiver=s.id WHERE a.ctx=$1 AND a.recipient=$2 ORDER BY s.created,s.id")
            .bind(&p.context)
            .bind(&p.id)
            .fetch_all(tx)
            .await?;
        Ok(rows
            .into_iter()
            .map(|(id, created)| {
                json!({"id":id,"session_id":id,"created_at":created,"for":p.id,"active":true})
            })
            .collect())
    }
    /// Whether an account uses this receiver.
    pub async fn is_identified(&self, tx: &mut PgConnection, receiver: &str) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM receiver_accounts WHERE receiver=$1)")
                .bind(receiver)
                .fetch_one(tx)
                .await?,
        )
    }
    pub async fn register_receiver_apps(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
        apps: &[String],
    ) -> Result<()> {
        if apps.len() > 100 || apps.iter().any(|app| !v::app_id(app)) {
            return Err(v_err("app_ids must contain at most 100 Silicon Apps IDs."));
        }
        let owner = anonymous(receiver);
        db::lock_recipients(tx, ACCOUNTS, &[&owner]).await?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM receiver_sessions WHERE id=$1)")
                .bind(receiver)
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            return Err(Error::not_found());
        }
        if self.is_identified(tx, receiver).await? {
            return Err(v_err(
                "Identified sessions must subscribe through a User verification proof.",
            ));
        }
        let ids: Vec<String> = apps.iter().map(|_| id("sub")).collect();
        sqlx::query("INSERT INTO grants(id,ctx,app,recipient,active) SELECT u.id,'accounts',u.app,$3,true FROM unnest($1::text[],$2::text[]) u(id,app) ON CONFLICT(ctx,app,recipient) DO UPDATE SET active=true")
            .bind(&ids)
            .bind(apps)
            .bind(&owner)
            .execute(tx)
            .await?;
        Ok(())
    }
    /// Refuses a receiver that is gone, or that does not use this sign-in. Its connection may be
    /// on any copy.
    pub async fn authorized(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
        p: &Principal,
    ) -> Result<()> {
        let (connected, attached): (bool, bool) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM receiver_sessions s JOIN copies c ON c.id=s.copy WHERE s.id=$1),EXISTS(SELECT 1 FROM receiver_accounts WHERE receiver=$1 AND ctx=$2 AND recipient=$3 AND auth_session=$4)")
            .bind(receiver)
            .bind(&p.context)
            .bind(&p.id)
            .bind(&p.session)
            .fetch_one(tx)
            .await?;
        if !connected {
            return Err(Error::new(
                409,
                "receiver_gone",
                "The receiver connection is no longer available.",
                "Authenticate on the current connection before creating or reattaching a hook.",
            ));
        }
        if !attached {
            return Err(Error::new(
                403,
                "permission_denied",
                "The receiver has not authenticated this account session.",
                "Send subscribe with an empty webhook list first.",
            ));
        }
        Ok(())
    }
    /// The next tings for a connection itself. Call `written` after they went out.
    pub async fn offer_session(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
    ) -> Result<Option<Direct>> {
        type Row = (String, String, String, String, String, Option<String>);
        loop {
            let rows: Vec<Row> = sqlx::query_as("SELECT t.id,t.app,t.recipient,t.type,t.body,d.batch FROM session_deliveries d JOIN tings t ON t.id=d.message WHERE d.receiver=$1 AND NOT t.read ORDER BY t.created,t.id LIMIT 100")
                .bind(receiver)
                .fetch_all(&mut *tx)
                .await?;
            if rows.is_empty() {
                return Ok(None);
            }
            let full = rows.len() == BATCH;
            let rules = Rules::load(
                tx,
                ACCOUNTS,
                rows.iter()
                    .map(|(_, app, owner, _, _, _)| (owner.as_str(), app.as_str())),
            )
            .await?;
            let accounts: Vec<String> =
                sqlx::query_scalar("SELECT recipient FROM receiver_accounts WHERE receiver=$1")
                    .bind(receiver)
                    .fetch_all(&mut *tx)
                    .await?;
            let anonymous = anonymous(receiver);
            let mut written = Written::default();
            let mut tings = vec![];
            let mut batch: Option<String> = None;
            let mut dropped = vec![];
            let mut quieted = BTreeMap::<String, Vec<String>>::new();
            let mut more = full;
            let mut bytes = 256;
            for (mid, app, owner, typ, body, row_batch) in rows {
                let mut body = current_body(&body, &typ, &owner)?;
                let mode = rules.mode(&owner, &app, &typ, body["from"].as_str())?;
                let eligible = rules.permits(&owner, &app, &body)
                    && mode != "blocked"
                    && if accounts.is_empty() {
                        owner == anonymous
                    } else {
                        accounts.contains(&owner)
                    };
                if !eligible
                    || (row_batch.is_some() && !rules.digest(&owner))
                    || (row_batch.is_none() && mode == "silent")
                {
                    dropped.push(mid.clone());
                    if eligible && mode == "silent" {
                        quieted.entry(owner).or_default().push(mid);
                    }
                    continue;
                }
                let size = body.to_string().len() + 1;
                if (!tings.is_empty() && batch != row_batch) || bytes + size > 1024 * 1024 {
                    more = true;
                    break;
                }
                bytes += size;
                batch = row_batch;
                body["silent"] = batch.is_some().into();
                tings.push(body);
                written.tings.push(mid);
                written.recipients.push(owner);
            }
            if !dropped.is_empty() {
                sqlx::query("DELETE FROM session_deliveries WHERE receiver=$1 AND message=ANY($2)")
                    .bind(receiver)
                    .bind(&dropped)
                    .execute(&mut *tx)
                    .await?;
            }
            for (owner, tings) in quieted {
                Self::quiet(tx, ACCOUNTS, &owner, &tings).await?;
            }
            if tings.is_empty() {
                if full && !dropped.is_empty() {
                    continue;
                }
                return Ok(None);
            }
            written.digest = batch.is_some();
            let op = if written.digest {
                "silent_digest"
            } else {
                "tings"
            };
            return Ok(Some(Direct {
                message: json!({"op":op,"session_id":receiver,"digest_id":batch,"tings":tings}),
                written,
                more,
            }));
        }
    }
    /// The receivers of this copy, and whether there is something to do for each.
    pub async fn receivers(&self, db: &Db, copy: &str) -> Result<Vec<(String, bool)>> {
        Ok(sqlx::query_as(concat!(
            "SELECT r.id,EXISTS(SELECT 1 FROM receiver_events e WHERE e.receiver=r.id) OR EXISTS(SELECT 1 FROM session_deliveries d JOIN tings t ON t.id=d.message WHERE d.receiver=r.id AND NOT t.read) OR EXISTS(SELECT 1 FROM hooks h WHERE h.receiver=r.id AND ",
            has_offer!(),
            ") FROM receiver_sessions r WHERE r.copy=$1"
        ))
        .bind(copy)
        .fetch_all(db.pool())
        .await?)
    }

    // Hooks -----------------------------------------------------------------------------------

    pub async fn hooks(&self, tx: &mut PgConnection, p: &Principal) -> Result<Vec<Value>> {
        let rows: Vec<(String, Option<String>, String, i64)> = sqlx::query_as(concat!(
            "SELECT h.id,h.receiver,h.state,(SELECT count(*) FROM deliveries d JOIN tings t ON t.id=d.message WHERE d.hook=h.id AND NOT d.read AND (d.digest OR (t.created>=",
            months_ago!("3"),
            " AND ((NOT t.read AND NOT t.silent) OR t.created>=",
            months_ago!("1"),
            ")))) FROM hooks h WHERE h.ctx=$1 AND h.recipient=$2 ORDER BY h.id"
        ))
        .bind(&p.context)
        .bind(&p.id)
        .fetch_all(tx)
        .await?;
        Ok(rows.into_iter().map(|(id,receiver,state,pending)|json!({"id":id,"receiver_id":receiver,"for":p.id,"state":state,"pending":pending})).collect())
    }
    /// The answer to the same request before. Until the transaction ends, no copy can create a
    /// hook with this key.
    pub async fn hook_retry(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        key: &str,
        b: &Value,
    ) -> Result<Option<Value>> {
        db::lock_key(tx, &["hook", &p.context, &p.id, key]).await?;
        let Some((fingerprint, response)) =
            Self::answered(tx, &p.context, &p.id, "hook", key).await?
        else {
            return Ok(None);
        };
        // Compare the stored serialized fingerprint, not a JSON string value.
        let asked = b.to_string();
        if fingerprint != asked {
            return Err(conflict(
                "idempotency_conflict",
                "The webhook key belongs to a different creation request.",
            ));
        }
        Ok(Some(decode(&response)?))
    }
    pub async fn create_hook(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        receiver: &str,
        key: &str,
        b: &Value,
    ) -> Result<Value> {
        let hid = id("hook");
        db::lock_recipients(tx, &p.context, &[&p.id]).await?;
        sqlx::query("INSERT INTO hooks(id,ctx,recipient,state,receiver,session) VALUES($1,$2,$3,'connected',$4,$5)")
            .bind(&hid)
            .bind(&p.context)
            .bind(&p.id)
            .bind(receiver)
            .bind(&p.session)
            .execute(&mut *tx)
            .await?;
        let backlog: Vec<(String, String, String, String)> = sqlx::query_as(concat!(
            "SELECT id,app,type,body FROM tings WHERE ctx=$1 AND recipient=$2 AND NOT read AND NOT silent AND created>=",
            months_ago!("3"),
            " AND (session_id IS NULL OR session_id=$3)"
        ))
        .bind(&p.context)
        .bind(&p.id)
        .bind(receiver)
        .fetch_all(&mut *tx)
        .await?;
        let rules = Rules::load(
            tx,
            &p.context,
            backlog
                .iter()
                .map(|(_, app, _, _)| (p.id.as_str(), app.as_str())),
        )
        .await?;
        let mut open = vec![];
        for (mid, app, typ, body) in backlog {
            let body = decode(&body)?;
            if rules.permits(&p.id, &app, &body)
                && rules.mode(&p.id, &app, &typ, body["from"].as_str())? == "allowed"
            {
                open.push(mid);
            }
        }
        sqlx::query("INSERT INTO deliveries(hook,message) SELECT $1,m FROM unnest($2::text[]) m")
            .bind(&hid)
            .bind(&open)
            .execute(&mut *tx)
            .await?;
        let result = json!({"id":hid,"receiver_id":receiver,"for":p.id,"state":"connected","pending":open.len()});
        Self::answer(
            tx,
            (&p.context, &p.id, "hook", key),
            &b.to_string(),
            &result,
        )
        .await?;
        db::wake(tx, &[receiver.to_owned()]).await?;
        Ok(result)
    }
    /// Gives existing hooks to this receiver, and tells the receivers that had them before.
    pub async fn bind(
        &self,
        tx: &mut PgConnection,
        p: &Principal,
        receiver: &str,
        ids: &[String],
        explicit: bool,
        takeover: bool,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        db::lock_recipients(tx, &p.context, &[&p.id]).await?;
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT id,state,receiver FROM hooks WHERE id=ANY($1) AND ctx=$2 AND recipient=$3",
        )
        .bind(ids)
        .bind(&p.context)
        .bind(&p.id)
        .fetch_all(&mut *tx)
        .await?;
        let mut replaced = vec![];
        for hid in ids {
            let (_, state, old) = rows
                .iter()
                .find(|(id, _, _)| id == hid)
                .ok_or_else(Error::not_found)?;
            if !explicit && (state == "paused" || state == "detached") {
                return Err(Error::new(
                    409,
                    "hook_in_use",
                    "This hook requires explicit reattachment.",
                    "Run ting webhook URL --id ID or daemon reconnect for a paused hook.",
                ));
            }
            if let Some(old) = old.as_ref().filter(|r| *r != receiver) {
                if !takeover {
                    return Err(Error::new(
                        409,
                        "hook_in_use",
                        "The hook has another active receiver.",
                        "Use explicit takeover to move this destination.",
                    ));
                }
                replaced.push((old.clone(), hid.clone()));
            }
        }
        sqlx::query("UPDATE hooks SET state='connected',receiver=$1,session=$2 WHERE id=ANY($3)")
            .bind(receiver)
            .bind(&p.session)
            .bind(ids)
            .execute(&mut *tx)
            .await?;
        Self::reset_offers(tx, ids).await?;
        Self::pause(tx, &replaced, "binding_replaced").await?;
        db::wake(tx, &[receiver.to_owned()]).await
    }
    /// The next receiver gets everything again that is not read.
    async fn reset_offers(tx: &mut PgConnection, hooks: &[String]) -> Result<()> {
        sqlx::query("UPDATE deliveries SET delivery=false,offer_receiver=NULL,last_offer=0 WHERE hook=ANY($1) AND NOT read AND (delivery OR offer_receiver IS NOT NULL OR last_offer<>0)")
            .bind(hooks)
            .execute(tx)
            .await?;
        Ok(())
    }
    /// Takes these hooks (receiver, hook) from their receivers.
    async fn release_hooks(
        tx: &mut PgConnection,
        hooks: &[(String, String)],
        state: &str,
    ) -> Result<()> {
        if hooks.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = hooks.iter().map(|(_, hook)| hook.clone()).collect();
        sqlx::query("UPDATE hooks SET receiver=NULL,session=NULL,state=$1 WHERE id=ANY($2)")
            .bind(state)
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        Self::reset_offers(tx, &ids).await
    }
    pub async fn detach(&self, tx: &mut PgConnection, p: &Principal, hid: &str) -> Result<()> {
        db::lock_recipients(tx, &p.context, &[&p.id]).await?;
        let row: Option<Option<String>> = sqlx::query_scalar(
            "SELECT receiver FROM hooks WHERE id=$1 AND ctx=$2 AND recipient=$3",
        )
        .bind(hid)
        .bind(&p.context)
        .bind(&p.id)
        .fetch_optional(&mut *tx)
        .await?;
        let old = row.ok_or_else(Error::not_found)?;
        Self::release_hooks(tx, &[(String::new(), hid.to_owned())], "detached").await?;
        if let Some(old) = old {
            Self::pause(tx, &[(old, hid.to_owned())], "hook_detached").await?;
        }
        Ok(())
    }
    /// Stops all hooks of a recipient because what they may get has changed.
    pub async fn invalidate(
        &self,
        tx: &mut PgConnection,
        ctx: &str,
        recipient: &str,
        reason: &str,
    ) -> Result<()> {
        db::lock_recipients(tx, ctx, &[recipient]).await?;
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT receiver,id FROM hooks WHERE ctx=$1 AND recipient=$2 AND receiver IS NOT NULL ORDER BY receiver,id")
            .bind(ctx)
            .bind(recipient)
            .fetch_all(&mut *tx)
            .await?;
        Self::release_hooks(tx, &rows, "disconnected").await?;
        Self::pause(tx, &rows, reason).await
    }
    pub async fn unsubscribe(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
        ids: &[String],
        pause: bool,
    ) -> Result<()> {
        let mut recipients: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT recipient FROM hooks WHERE id=ANY($1) AND receiver=$2",
        )
        .bind(ids)
        .bind(receiver)
        .fetch_all(&mut *tx)
        .await?;
        recipients.sort_unstable();
        db::lock_recipients(tx, ACCOUNTS, &recipients).await?;
        let held: i64 =
            sqlx::query_scalar("SELECT count(*) FROM hooks WHERE id=ANY($1) AND receiver=$2")
                .bind(ids)
                .bind(receiver)
                .fetch_one(&mut *tx)
                .await?;
        if held < ids.len() as i64 {
            return Err(Error::not_found());
        }
        let hooks: Vec<_> = ids
            .iter()
            .map(|hid| (receiver.to_owned(), hid.clone()))
            .collect();
        Self::release_hooks(tx, &hooks, if pause { "paused" } else { "disconnected" }).await
    }
    /// The connected hooks of a receiver: ID, account and sign-in.
    pub async fn active_hooks(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
    ) -> Result<Vec<(String, String, String)>> {
        Ok(sqlx::query_as("SELECT id,recipient,COALESCE(session,'') FROM hooks WHERE receiver=$1 AND state='connected' ORDER BY id")
            .bind(receiver)
            .fetch_all(tx)
            .await?)
    }
    /// The connected hooks of a receiver that have something to offer now.
    pub async fn hooks_with_offers(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(concat!(
            "SELECT h.id FROM hooks h WHERE h.receiver=$1 AND ",
            has_offer!(),
            " ORDER BY h.id"
        ))
        .bind(receiver)
        .fetch_all(tx)
        .await?)
    }
    /// The next batch for a hook. The recipient is locked.
    pub async fn offer(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
        hid: &str,
    ) -> Result<Option<Value>> {
        type Row = (String, String, String, String, bool);
        let hook: Option<(String, String, bool)> = sqlx::query_as(concat!(
            "SELECT h.ctx,h.recipient,",
            busy!(),
            " FROM hooks h WHERE h.id=$1 AND h.receiver=$2 AND h.state='connected'"
        ))
        .bind(hid)
        .bind(receiver)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((ctx, owner, busy)) = hook else {
            return Ok(None);
        };
        loop {
            let rows: Vec<Row> = sqlx::query_as(concat!(
                "SELECT t.id,t.app,t.type,t.body,d.digest FROM hooks h JOIN deliveries d ON d.hook=h.id JOIN tings t ON t.id=d.message WHERE h.id=$1 AND ",
                open!(),
                " AND (NOT $2 OR (",
                unconfirmed!(),
                ")) ORDER BY t.created,t.id LIMIT 100"
            ))
            .bind(hid)
            .bind(busy)
            .fetch_all(&mut *tx)
            .await?;
            let full = rows.len() == BATCH;
            let rules = Rules::load(
                tx,
                &ctx,
                rows.iter()
                    .map(|(_, app, _, _, _)| (owner.as_str(), app.as_str())),
            )
            .await?;
            let mut tings = vec![];
            let mut offered = vec![];
            let mut dropped = vec![];
            let mut bytes = 256;
            let mut digest = false;
            for (mid, app, typ, body, row_digest) in rows {
                let mut body = current_body(&body, &typ, &owner)?;
                let mode = rules.mode(&owner, &app, &typ, body["from"].as_str())?;
                if (row_digest && !rules.digest(&owner))
                    || !rules.permits(&owner, &app, &body)
                    || mode == "blocked"
                    || (!row_digest && mode == "silent")
                {
                    dropped.push(mid);
                    continue;
                }
                let size = body.to_string().len() + 1;
                if (!tings.is_empty() && digest != row_digest) || bytes + size > 1024 * 1024 {
                    break;
                }
                bytes += size;
                digest = row_digest;
                body["silent"] = digest.into();
                body.as_object_mut().unwrap().remove("read");
                tings.push(body);
                offered.push(mid);
            }
            if !dropped.is_empty() {
                sqlx::query("DELETE FROM deliveries WHERE hook=$1 AND message=ANY($2)")
                    .bind(hid)
                    .bind(&dropped)
                    .execute(&mut *tx)
                    .await?;
            }
            if tings.is_empty() {
                if full && !dropped.is_empty() {
                    continue;
                }
                return Ok(None);
            }
            if digest {
                // The delivery itself stays open until the hook confirms it.
                Self::digest_sent(tx, &offered).await?;
            }
            sqlx::query(concat!(
                "UPDATE deliveries SET offered=true,offer_receiver=$1,last_offer=",
                epoch!(),
                " WHERE hook=$2 AND message=ANY($3)"
            ))
            .bind(receiver)
            .bind(hid)
            .bind(&offered)
            .execute(tx)
            .await?;
            let op = if digest { "silent_digest" } else { "tings" };
            return Ok(Some(
                json!({"op":op,"webhook_id":hid,"session_id":receiver,"tings":tings}),
            ));
        }
    }
    pub async fn ack(
        &self,
        tx: &mut PgConnection,
        receiver: &str,
        hid: &str,
        ids: &[String],
        kind: &str,
    ) -> Result<(String, String, bool)> {
        const OWNER: &str =
            "SELECT ctx,recipient FROM hooks WHERE id=$1 AND receiver=$2 AND state='connected'";
        if kind != "read" && kind != "delivery" {
            return Err(v_err("ACK kind must be delivery or read."));
        }
        let owner: Option<(String, String)> = sqlx::query_as(OWNER)
            .bind(hid)
            .bind(receiver)
            .fetch_optional(&mut *tx)
            .await?;
        let (ctx, owner) = owner.ok_or_else(Error::not_found)?;
        db::lock_recipients(tx, &ctx, &[&owner]).await?;
        let still: Option<(String, String)> = sqlx::query_as(OWNER)
            .bind(hid)
            .bind(receiver)
            .fetch_optional(&mut *tx)
            .await?;
        still.ok_or_else(Error::not_found)?;
        let rows: Vec<(bool, Option<String>, bool)> = sqlx::query_as(
            "SELECT offered,offer_receiver,read FROM deliveries WHERE hook=$1 AND message=ANY($2)",
        )
        .bind(hid)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
        let valid = rows.len() == ids.len()
            && rows.iter().all(|(offered, offer, read)| {
                *read || (*offered && (kind == "read" || offer.as_deref() == Some(receiver)))
            });
        if !valid {
            return Err(Error::new(
                400,
                "invalid_ack",
                "An ID was not offered to this hook on an authorized binding.",
                "ACK only IDs received for this hook; no IDs were changed.",
            ));
        }
        if kind == "delivery" {
            sqlx::query("UPDATE deliveries SET delivery=true WHERE hook=$1 AND message=ANY($2) AND NOT delivery")
                .bind(hid)
                .bind(ids)
                .execute(tx)
                .await?;
            return Ok((ctx, owner, false));
        }
        // Replayed completion must not undo an app's later mark-unread.
        let completed: Vec<String> = sqlx::query_scalar("UPDATE deliveries SET read=true,delivery=true WHERE hook=$1 AND message=ANY($2) AND NOT read RETURNING message")
            .bind(hid)
            .bind(ids)
            .fetch_all(&mut *tx)
            .await?;
        let expired: bool = sqlx::query_scalar(concat!(
            "SELECT EXISTS(SELECT 1 FROM tings t WHERE t.id=ANY($1) AND NOT t.read AND t.created<",
            months_ago!("1"),
            " AND NOT EXISTS(SELECT 1 FROM deliveries d WHERE d.message=t.id AND d.digest AND NOT d.read))"
        ))
        .bind(&completed)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query("UPDATE tings SET read=true WHERE id=ANY($1) AND NOT read")
            .bind(&completed)
            .execute(tx)
            .await?;
        Ok((ctx, owner, expired))
    }

    // Cleaning --------------------------------------------------------------------------------

    /// Recipients with a connected hook that still waits for a ting past its keeping time.
    pub async fn expired_owners(&self, db: &Db) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as(concat!(
            "SELECT DISTINCT h.ctx,h.recipient FROM hooks h JOIN deliveries d ON d.hook=h.id JOIN tings t ON t.id=d.message WHERE h.receiver IS NOT NULL AND NOT d.read AND NOT d.digest AND (t.created<",
            months_ago!("3"),
            " OR ((t.read OR t.silent) AND t.created<",
            months_ago!("1"),
            "))"
        ))
        .fetch_all(db.pool())
        .await?)
    }
    /// Deletes everything past its keeping time, in small transactions. All copies may do this at
    /// once: they take turns for each recipient, and the second one finds nothing left.
    pub async fn prune(&self, db: &Db) -> Result<u64> {
        const MANY: usize = 1000;
        let owners: Vec<(String, String)> = sqlx::query_as(concat!(
            "SELECT DISTINCT t.ctx,t.recipient FROM tings t WHERE ",
            expired!()
        ))
        .fetch_all(db.pool())
        .await?;
        let mut removed = 0;
        for (ctx, owner) in &owners {
            loop {
                let count = transaction!(db, |tx| {
                    if !db::try_lock_key(&mut tx, &["clean", ctx, owner]).await? {
                        return Ok(0);
                    }
                    db::lock_recipients(&mut tx, ctx, &[owner]).await?;
                    let old: Vec<String> = sqlx::query_scalar(concat!(
                        "SELECT t.id FROM tings t WHERE t.ctx=$1 AND t.recipient=$2 AND ",
                        expired!(),
                        " LIMIT $3"
                    ))
                    .bind(ctx)
                    .bind(owner)
                    .bind(MANY as i64)
                    .fetch_all(&mut *tx)
                    .await?;
                    for sql in [
                        "DELETE FROM deliveries WHERE message=ANY($1)",
                        "DELETE FROM tings WHERE id=ANY($1)",
                    ] {
                        sqlx::query(sql).bind(&old).execute(&mut *tx).await?;
                    }
                    Ok(old.len())
                })?;
                removed += count as u64;
                if count < MANY {
                    break;
                }
            }
        }
        for sql in [
            concat!(
                "DELETE FROM keys WHERE ctid=ANY(ARRAY(SELECT ctid FROM keys WHERE expires<=",
                epoch!(),
                " LIMIT 5000 FOR UPDATE SKIP LOCKED))"
            ),
            concat!(
                "DELETE FROM cursors WHERE ctid=ANY(ARRAY(SELECT ctid FROM cursors WHERE expires<=",
                epoch!(),
                " LIMIT 5000 FOR UPDATE SKIP LOCKED))"
            ),
            concat!(
                "DELETE FROM login_attempts WHERE ctid=ANY(ARRAY(SELECT ctid FROM login_attempts WHERE expires<=",
                epoch!(),
                " LIMIT 5000 FOR UPDATE SKIP LOCKED))"
            ),
        ] {
            while sqlx::query(sql).execute(db.pool()).await?.rows_affected() == 5000 {}
        }
        Ok(removed)
    }

    // Lists and browser sign-in ---------------------------------------------------------------

    pub async fn page(
        &self,
        tx: &mut PgConnection,
        mut rows: Vec<Value>,
        binding: &str,
        f: &Value,
        ting: bool,
    ) -> Result<Value> {
        let limit = match f.get("limit") {
            None => 50,
            Some(v) => v
                .as_u64()
                .filter(|x| *x >= 1 && *x <= 100)
                .ok_or_else(|| v_err("limit must be an integer from 1 to 100."))?
                as usize,
        };
        let mut filters = f.clone();
        filters.as_object_mut().unwrap().remove("cursor");
        filters.as_object_mut().unwrap().remove("limit");
        let binding = format!("{binding}:{}", filters);
        let (position, mut boundary) = if let Some(c) = f.get("cursor") {
            let c = c.as_str().ok_or_else(cursor_err)?;
            let state: Option<(String, String, String)> = sqlx::query_as(concat!(
                "SELECT binding,position,boundary FROM cursors WHERE id=$1 AND expires>",
                epoch!()
            ))
            .bind(c)
            .fetch_optional(&mut *tx)
            .await?;
            let (b, pos, upper) = state.ok_or_else(cursor_err)?;
            if b != binding {
                return Err(cursor_err());
            }
            (
                Some(serde_json::from_str::<Vec<String>>(&pos).map_err(|_| cursor_err())?),
                upper,
            )
        } else {
            (None, String::new())
        };
        let key = |r: &Value| -> Vec<String> {
            if ting {
                vec![
                    r["created_at"].as_str().unwrap_or_default().into(),
                    r["id"].as_str().unwrap_or_default().into(),
                ]
            } else if let Some(id) = r["id"].as_str().or(r["webhook_id"].as_str()) {
                vec![id.into()]
            } else if r.get("enabled").is_some() {
                vec![
                    r["app_id"].as_str().unwrap_or_default().into(),
                    r["service"].as_str().unwrap_or_default().into(),
                    r["type"].as_str().unwrap_or_default().into(),
                    r["from"].as_str().unwrap_or_default().into(),
                ]
            } else {
                vec![
                    r["type"]
                        .as_str()
                        .or(r["app_id"].as_str())
                        .unwrap_or_default()
                        .into(),
                ]
            }
        };
        if !ting {
            if position.is_none() {
                boundary = serde_json::to_string(&rows.iter().map(&key).collect::<Vec<_>>())?;
            }
            let allowed: HashSet<Vec<String>> = serde_json::from_str::<Vec<Vec<String>>>(&boundary)
                .map_err(|_| cursor_err())?
                .into_iter()
                .collect();
            rows.retain(|r| allowed.contains(&key(r)));
        }
        rows.sort_by_key(&key);
        if ting {
            rows.reverse();
            if position.is_none() {
                // The newest ting on the first page, so no clock has to agree with another one.
                boundary = rows
                    .first()
                    .map(&key)
                    .map_or(String::new(), |mut key| key.swap_remove(0));
            }
            rows.retain(|r| {
                r["created_at"]
                    .as_str()
                    .is_some_and(|s| s <= boundary.as_str())
            })
        }
        if let Some(last) = position {
            rows.retain(|r| if ting { key(r) < last } else { key(r) > last });
        }
        let more = rows.len() > limit;
        let items: Vec<_> = rows.into_iter().take(limit).collect();
        let position = items.last().map(key);
        let mut out = json!({"items":items});
        if more {
            let c = id("cur");
            sqlx::query(concat!(
                "INSERT INTO cursors(id,binding,position,boundary,expires) VALUES($1,$2,$3,$4,",
                epoch!(),
                "+86400)"
            ))
            .bind(&c)
            .bind(binding)
            .bind(serde_json::to_string(&position.unwrap())?)
            .bind(boundary)
            .execute(tx)
            .await?;
            out["next_cursor"] = c.into();
        }
        Ok(out)
    }
    pub async fn login_attempt(&self, db: &Db, next: &str) -> Result<String> {
        let state = id("login");
        sqlx::query(concat!(
            "INSERT INTO login_attempts(id,next,expires) VALUES($1,$2,",
            epoch!(),
            "+600)"
        ))
        .bind(&state)
        .bind(next)
        .execute(db.pool())
        .await?;
        Ok(state)
    }
    pub async fn read_login_attempt(&self, db: &Db, state: &str) -> Result<String> {
        // The attempt stays for its ten minutes: it says where a reloaded callback leads, and lets
        // the browser try again if Accounts did not answer.
        let next: Option<String> = sqlx::query_scalar(concat!(
            "SELECT next FROM login_attempts WHERE id=$1 AND expires>",
            epoch!()
        ))
        .bind(state)
        .fetch_optional(db.pool())
        .await?;
        next.ok_or_else(|| v_err("This browser login attempt has expired. Start sign-in again."))
    }
    /// Whether this call is the one that changed the attempt from `before` to `after`.
    pub async fn finish_login_attempt(
        &self,
        db: &Db,
        state: &str,
        before: &str,
        after: &str,
    ) -> Result<bool> {
        let changed = sqlx::query("UPDATE login_attempts SET next=$3 WHERE id=$1 AND next=$2")
            .bind(state)
            .bind(before)
            .bind(after)
            .execute(db.pool())
            .await?;
        Ok(changed.rows_affected() == 1)
    }
}
fn v_err(s: &str) -> Error {
    Error::invalid(s)
}
fn cursor_err() -> Error {
    Error::new(
        400,
        "invalid_cursor",
        "The cursor is invalid, expired or belongs to another query.",
        "Start a new list request without a cursor.",
    )
}

fn next_schedule(time: &str, timezone: &str, after: i64) -> Result<i64> {
    use chrono::{NaiveTime, TimeZone, Utc};
    if time.len() != 5
        || time.as_bytes()[2] != b':'
        || !time
            .bytes()
            .enumerate()
            .all(|(i, c)| i == 2 || c.is_ascii_digit())
    {
        return Err(v_err("time must use HH:MM in 24-hour format."));
    }
    let time = NaiveTime::parse_from_str(time, "%H:%M")
        .map_err(|_| v_err("time must use HH:MM in 24-hour format."))?;
    let zone: chrono_tz::Tz = timezone
        .parse()
        .map_err(|_| v_err("timezone must be an IANA time zone, such as Asia/Kolkata."))?;
    let local = chrono::DateTime::<Utc>::from_timestamp(after, 0)
        .ok_or_else(|| v_err("Invalid schedule timestamp."))?
        .with_timezone(&zone);
    for day in 0..3 {
        let date = local.date_naive() + chrono::Days::new(day);
        let scheduled = date.and_time(time);
        // A skipped DST time runs at the first valid minute after the gap; a repeated time runs once.
        for minute in 0..=180 {
            if let Some(candidate) = zone
                .from_local_datetime(&(scheduled + chrono::Duration::minutes(minute)))
                .earliest()
            {
                if candidate.timestamp() > after {
                    return Ok(candidate.timestamp());
                }
                break;
            }
        }
    }
    Err(v_err("Could not calculate the next scheduled time."))
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
