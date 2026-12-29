//! Silicon Accounts owns identity and session lifetime; upstream tokens stay encrypted here.
use crate::{
    db::Db,
    error::{Error, Result},
    validation as v,
};
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use axum::http::HeaderMap;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use silicon_accounts_client::{AccountsClient, Introspection, TokenChecker, TokenCheckerOptions};
use sqlx::{PgConnection, PgExecutor};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Principal {
    pub context: String,
    /// Immutable Accounts UUID, never a mutable c:/si: handle.
    pub id: String,
    pub kind: String,
    pub session: String,
}
pub struct Proof {
    pub context: String,
    pub app_id: String,
    pub actor_id: String,
    pub expires_at: i64,
}
pub struct AppAuthority {
    pub context: String,
    pub app_id: String,
    pub expires_at: i64,
}
#[derive(Clone, Serialize, Deserialize)]
struct Session {
    uuid: String,
    id: String,
    kind: String,
    refresh: String,
    expires: i64,
}
pub struct Auth {
    prefixes: crate::namespaces::Prefixes,
    db: Db,
    cipher: Aes256Gcm,
    accounts: String,
    app_id: String,
    app_secret: String,
    apps_url: String,
    http: reqwest::Client,
    checker: TokenChecker,
    sign_in_page: Mutex<Option<(Instant, url::Url)>>,
}
/// How long a login waits for the answer that another copy gets for the same credential.
const SAME_LOGIN: Duration = Duration::from_secs(20);
/// The longest that Accounts or Apps may take, also when they are asked twice.
const UPSTREAM: Duration = Duration::from_secs(20);
/// How long Accounts lets others keep its discovery document.
const DISCOVERY: Duration = Duration::from_secs(300);
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
pub fn hash(value: &[u8]) -> String {
    hex::encode(Sha256::digest(value))
}
pub fn secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}
fn storage(_: impl std::fmt::Display) -> Error {
    Error::unavailable("Credential storage is unavailable; retry the same operation.")
}
fn unavailable() -> Error {
    Error::unavailable(
        "Silicon Accounts could not confirm authority. Your saved session is unchanged; retry shortly.",
    )
}
/// Whether the connection ended before an answer came. A timeout, a refused connection and an
/// answer with any status are not that.
pub fn connection_broke(error: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    std::iter::successors(Some(error), |error| (*error).source()).any(|error| {
        error
            .downcast_ref::<hyper::Error>()
            .is_some_and(|e| e.is_incomplete_message() || e.is_canceled())
            || error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                // The last one is how TLS reports it.
                matches!(
                    e.kind(),
                    ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof
                )
            })
    })
}
fn expired() -> Error {
    Error::new(
        401,
        "session_expired",
        "This session has expired or was revoked.",
        "Sign in through Silicon Accounts again.",
    )
}
fn forbidden() -> Error {
    Error::new(
        403,
        "permission_denied",
        "This account or proof cannot perform this operation.",
        "Use an app author account or a proof with the required Ting scope.",
    )
}
fn timestamp(value: &Value) -> Result<i64> {
    value
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|s| s.timestamp())
        .ok_or_else(unavailable)
}
fn iso(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
fn identity(account: &Value) -> Result<(&str, &str, &str)> {
    let uuid = account["uuid"]
        .as_str()
        .filter(|s| uuid::Uuid::parse_str(s).is_ok_and(|u| u.to_string() == *s))
        .ok_or_else(unavailable)?;
    let id = account["id"].as_str().ok_or_else(unavailable)?;
    let kind = account["kind"]
        .as_str()
        .filter(|k| v::actor_kind(id) == Some(*k))
        .ok_or_else(unavailable)?;
    Ok((uuid, id, kind))
}
impl Auth {
    pub fn new(config: &crate::Config, db: Db) -> anyhow::Result<Self> {
        // For clients that do not name a provider themselves, like the one of `checker`: this one
        // offers post-quantum key exchange first. `ting_client::tls` names it.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let key = hex::decode(&config.encryption_key)?;
        anyhow::ensure!(
            key.len() == 32,
            "TING_ENCRYPTION_KEY must contain 32 random bytes in hex"
        );
        Ok(Self {
            prefixes: config.type_prefix_aliases.clone(),
            db,
            cipher: Aes256Gcm::new_from_slice(&key)
                .map_err(|_| anyhow::anyhow!("Invalid encryption key"))?,
            accounts: config.accounts_url.trim_end_matches('/').into(),
            app_id: config.accounts_app_id.clone(),
            app_secret: config.accounts_app_secret.clone(),
            apps_url: config.apps_url.trim_end_matches('/').into(),
            http: reqwest::Client::builder()
                .use_preconfigured_tls(ting_client::tls::config_with_system_roots())
                .timeout(UPSTREAM)
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("silicon-ting-server/", env!("CARGO_PKG_VERSION")))
                .build()?,
            checker: TokenChecker::with_options(
                AccountsClient::builder()
                    .base_url(&config.accounts_url)
                    .user_agent(concat!("silicon-ting-server/", env!("CARGO_PKG_VERSION")))
                    .timeout(UPSTREAM)
                    .max_retries(1)
                    .build()?,
                &config.accounts_app_id,
                &config.accounts_app_secret,
                TokenCheckerOptions {
                    remember_for: config.remember_sign_ins,
                    // Ting exchanges no refresh token. Code that does must remove this.
                    never_refreshes: true,
                    ..Default::default()
                },
            ),
            sign_in_page: Mutex::new(None),
        })
    }
    /// The page where people sign in, as the configured Accounts publishes it. It is not derived
    /// from the backend address, so changing that one address is enough.
    pub async fn sign_in_page(&self) -> Result<url::Url> {
        let known = self.sign_in_page.lock().unwrap().clone();
        if let Some((read, page)) = &known
            && read.elapsed() < DISCOVERY
        {
            return Ok(page.clone());
        }
        match self.discover_sign_in_page().await {
            Ok(page) => {
                *self.sign_in_page.lock().unwrap() = Some((Instant::now(), page.clone()));
                Ok(page)
            }
            // An Accounts outage should not lose a page that was right minutes ago.
            Err(error) => known.map(|(_, page)| page).ok_or(error),
        }
    }
    async fn discover_sign_in_page(&self) -> Result<url::Url> {
        let document = self
            .upstream(self.http.get(format!(
                "{}/.well-known/openid-configuration",
                self.accounts
            )))
            .await
            .map_err(|_| {
                Error::unavailable("Silicon Accounts could not be reached to start sign-in.")
            })?;
        document["authorization_endpoint"]
            .as_str()
            .and_then(|page| url::Url::parse(page).ok())
            .filter(|page| {
                ting_client::api_origin(&page.origin().ascii_serialization()).is_ok()
                    && page.username().is_empty()
                    && page.password().is_none()
                    && page.fragment().is_none()
            })
            .ok_or_else(|| {
                Error::unavailable("Silicon Accounts did not publish a usable sign-in page.")
            })
    }
    fn seal(&self, id: &str, value: &impl Serialize) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce);
        let data = serde_json::to_vec(value).map_err(storage)?;
        let bytes = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &data,
                    aad: id.as_bytes(),
                },
            )
            .map_err(storage)?;
        Ok([nonce.as_slice(), bytes.as_slice()].concat())
    }
    fn open<T: serde::de::DeserializeOwned>(&self, id: &str, bytes: &[u8]) -> Result<T> {
        if bytes.len() < 28 {
            return Err(storage("invalid ciphertext"));
        }
        let data = self
            .cipher
            .decrypt(
                Nonce::from_slice(&bytes[..12]),
                Payload {
                    msg: &bytes[12..],
                    aad: id.as_bytes(),
                },
            )
            .map_err(storage)?;
        serde_json::from_slice(&data).map_err(storage)
    }
    // Each sign-in belongs to the Accounts that issued it. Its refresh token goes nowhere else:
    // after an address change it waits, unused, until that Accounts is configured again.
    async fn session(&self, db: impl PgExecutor<'_>, id: &str) -> Result<Session> {
        self.stored_session(
            db,
            "SELECT payload FROM account_sessions WHERE id=$1 AND NOT revoked AND accounts=$2",
            id,
        )
        .await
    }
    async fn stored_session(
        &self,
        db: impl PgExecutor<'_>,
        sql: &'static str,
        id: &str,
    ) -> Result<Session> {
        let bytes: Option<Vec<u8>> = sqlx::query_scalar(sql)
            .bind(id)
            .bind(&self.accounts)
            .fetch_optional(db)
            .await
            .map_err(storage)?;
        let s: Session = self.open(id, &bytes.ok_or_else(expired)?)?;
        if s.expires <= now() {
            return Err(expired());
        }
        Ok(s)
    }
    async fn save(&self, id: &str, s: &Session) -> Result<()> {
        let bytes = self.seal(id, s)?;
        sqlx::query("UPDATE account_sessions SET payload=$1 WHERE id=$2 AND NOT revoked")
            .bind(bytes)
            .bind(id)
            .execute(self.db.pool())
            .await
            .map_err(storage)?;
        Ok(())
    }
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.accounts))
            .basic_auth(&self.app_id, Some(&self.app_secret))
    }
    /// Asks Accounts or Apps, and once more if the connection broke before an answer came. Only
    /// for requests that change nothing or carry an Idempotency-Key; others use `upstream_once`.
    async fn upstream(&self, r: reqwest::RequestBuilder) -> Result<Value> {
        let started = Instant::now();
        let again = r.try_clone();
        let response = match (r.send().await, again) {
            (Err(error), Some(again)) if connection_broke(&error) => {
                tracing::info!("the connection to Accounts or Apps broke; asking once more");
                let left = UPSTREAM.saturating_sub(started.elapsed());
                again.timeout(left).send().await
            }
            (response, _) => response,
        };
        Self::answer(response).await
    }
    async fn upstream_once(&self, r: reqwest::RequestBuilder) -> Result<Value> {
        Self::answer(r.send().await).await
    }
    async fn answer(response: reqwest::Result<reqwest::Response>) -> Result<Value> {
        let response = response.map_err(|_| unavailable())?;
        let status = response.status();
        let value: Value = response.json().await.map_err(|_| unavailable())?;
        if !status.is_success() {
            if value["error"] == "invalid_grant" {
                return Err(expired());
            }
            if status.as_u16() == 404 {
                return Err(Error::not_found());
            }
            // Invalid app credentials and dependency failures are not a user logout.
            return Err(unavailable());
        }
        Ok(value)
    }
    pub fn session_id(token: &str) -> Result<String> {
        if !token
            .strip_prefix("ting_")
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(expired());
        }
        Ok(hash(token.as_bytes()))
    }
    /// Whether Accounts still knows a sign-in. The checker remembers the answer for 30 minutes while it
    /// hears of sign-outs, and for `Config::remember_sign_ins` while it does not.
    async fn check(&self, refresh: &str) -> Result<Introspection> {
        // No error says that somebody signed out. The limit counts for a repeated question too.
        match tokio::time::timeout(UPSTREAM, self.checker.check(refresh)).await {
            Ok(Ok(token)) => Ok(token),
            Ok(Err(error)) => {
                tracing::warn!(%error, "a sign-in could not be checked");
                Err(unavailable())
            }
            Err(_) => Err(unavailable()),
        }
    }
    async fn live(&self, id: &str) -> Result<Session> {
        let mut s = self.session(self.db.pool(), id).await?;
        // Accounts checks the whole sign-in by its refresh token. Ting needs identity only; no
        // rotation means a lost refresh response cannot end a session.
        let token = self.check(&s.refresh).await?;
        if !token.active {
            return Err(expired());
        }
        if token.sub.as_ref() != Some(&s.uuid)
            || token.aud != Some(json!(self.app_id))
            || token.kind.map(|kind| kind.as_str()) != Some(s.kind.as_str())
            || token.token_type.as_deref() != Some("refresh_token")
            || token.exp.is_none_or(|exp| exp <= now())
        {
            return Err(unavailable());
        }
        if let Some(handle) = token
            .id
            .filter(|id| v::actor_kind(id) == Some(s.kind.as_str()))
            && handle != s.id
        {
            s.id = handle;
            self.save(id, &s).await?;
        }
        self.session(self.db.pool(), id).await?;
        Ok(s)
    }
    fn principal(id: &str, s: &Session) -> Principal {
        Principal {
            context: "accounts".into(),
            id: s.uuid.clone(),
            kind: s.kind.clone(),
            session: id.into(),
        }
    }
    pub async fn authenticate(&self, token: &str, _headers: &HeaderMap) -> Result<Principal> {
        let id = Self::session_id(token)?;
        let s = self.live(&id).await?;
        Ok(Self::principal(&id, &s))
    }
    pub async fn revalidate(&self, p: &Principal) -> Result<Principal> {
        let s = self.live(&p.session).await?;
        if s.uuid != p.id || s.kind != p.kind {
            return Err(expired());
        }
        Ok(Self::principal(&p.session, &s))
    }
    pub async fn authenticate_session(&self, id: &str) -> Result<Principal> {
        let s = self.live(id).await?;
        Ok(Self::principal(id, &s))
    }
    /// Refuses a sign-in that ended after `authenticate`.
    pub async fn check_session(&self, tx: &mut PgConnection, p: &Principal) -> Result<()> {
        Self::same(p, self.session(tx, &p.session).await?)
    }
    /// Like `check_session`, and nobody can sign it out before this transaction ends. For changes
    /// that give the sign-in to a receiver or a hook: signing out then finds and removes them.
    pub async fn hold_session(&self, tx: &mut PgConnection, p: &Principal) -> Result<()> {
        let s = self
            .stored_session(
                tx,
                "SELECT payload FROM account_sessions WHERE id=$1 AND NOT revoked AND accounts=$2 FOR SHARE",
                &p.session,
            )
            .await?;
        Self::same(p, s)
    }
    fn same(p: &Principal, s: Session) -> Result<()> {
        if s.uuid != p.id || s.kind != p.kind {
            return Err(expired());
        }
        Ok(())
    }
    /// The sign-ins of this list (account, session) that ended.
    pub async fn ended_sessions(
        &self,
        tx: &mut PgConnection,
        sign_ins: &[(String, String)],
    ) -> Result<Vec<String>> {
        let ids: Vec<&str> = sign_ins.iter().map(|(_, id)| id.as_str()).collect();
        let rows: Vec<(String, Vec<u8>)> = sqlx::query_as("SELECT id,payload FROM account_sessions WHERE id=ANY($1) AND NOT revoked AND accounts=$2")
            .bind(ids)
            .bind(&self.accounts)
            .fetch_all(tx)
            .await
            .map_err(storage)?;
        let mut ended = vec![];
        for (account, id) in sign_ins {
            let live = match rows.iter().find(|(row, _)| row == id) {
                Some((_, bytes)) => {
                    let s: Session = self.open(id, bytes)?;
                    s.expires > now() && s.uuid == *account
                }
                None => false,
            };
            if !live {
                ended.push(id.clone());
            }
        }
        Ok(ended)
    }
    pub fn check_proof(&self, p: &Proof) -> Result<()> {
        if p.expires_at <= now() {
            Err(expired())
        } else {
            Ok(())
        }
    }
    pub fn check_app(&self, p: &AppAuthority) -> Result<()> {
        if p.expires_at <= now() {
            Err(expired())
        } else {
            Ok(())
        }
    }
    fn tokens(value: &Value, _started: i64) -> Result<Session> {
        let (uuid, id, kind) = identity(&value["account"])?;
        let refresh = value["refresh_token"]
            .as_str()
            .filter(|s| s.starts_with("sar_"))
            .ok_or_else(unavailable)?;
        let expires = timestamp(&value["refresh_token_expires_at"])?;
        if expires <= now() {
            return Err(expired());
        }
        Ok(Session {
            uuid: uuid.into(),
            id: id.into(),
            kind: kind.into(),
            refresh: refresh.into(),
            expires,
        })
    }
    pub async fn login(&self, slt: &str, key: &str, _headers: &HeaderMap) -> Result<(u16, Value)> {
        if !slt.starts_with("slt_") || slt.len() > 8192 {
            return Err(Error::invalid(
                "Supply a Silicon Accounts short-lived token for Ting.",
            ));
        }
        self.exchange(
            key,
            slt,
            &[
                ("grant_type", "urn:silicon:params:oauth:grant-type:slt"),
                ("slt", slt),
            ],
            false,
        )
        .await
    }
    pub async fn login_code(
        &self,
        code: &str,
        key: &str,
        redirect: &str,
        verifier: &str,
    ) -> Result<(u16, Value)> {
        self.exchange(
            key,
            code,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect),
                ("code_verifier", verifier),
            ],
            true,
        )
        .await
    }
    /// The answer that another request saves for a repeated exchange, if it comes within seconds.
    async fn receipt(&self, operation: &str) -> Result<Option<(u16, Value)>> {
        for _ in 0..12 {
            let saved: Option<(Vec<u8>, String)> =
                sqlx::query_as("SELECT response,session FROM account_logins WHERE id=$1")
                    .bind(operation)
                    .fetch_optional(self.db.pool())
                    .await
                    .map_err(storage)?;
            if let Some((bytes, session)) = saved {
                self.session(self.db.pool(), &session).await?;
                return Ok(Some((200, self.open(operation, &bytes)?)));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok(None)
    }
    async fn exchange(
        &self,
        key: &str,
        credential: &str,
        form: &[(&str, &str)],
        // Whether to repeat an exchange that has no saved result, instead of refusing.
        repeat: bool,
    ) -> Result<(u16, Value)> {
        if !(16..=255).contains(&key.len()) || !key.bytes().all(|b| (33..=126).contains(&b)) {
            return Err(Error::invalid(
                "Idempotency-Key must contain 16–200 visible ASCII characters.",
            ));
        }
        let operation = hash(key.as_bytes());
        let credential_hash = hash(credential.as_bytes());
        // Accounts exchanges are single-use. The attempt is saved first, so a later login never
        // reuses a code and revokes its family. Only the copy that saved it asks Accounts; the
        // others wait for its answer. If its connection breaks, `upstream` repeats the exchange
        // with the same key, and Accounts gives the same sign-in again.
        let mut give_up: Option<Instant> = None;
        loop {
            // One statement, because another copy may save its answer at any moment. With two, this
            // login could miss the answer and then find its own credential used.
            let old: Option<(String, String, Vec<u8>, String)> = sqlx::query_as(
                "SELECT id,credential_hash,response,session FROM account_logins WHERE id=$1 OR credential_hash=$2 ORDER BY id<>$1 LIMIT 1",
            )
            .bind(&operation)
            .bind(&credential_hash)
            .fetch_optional(self.db.pool())
            .await
            .map_err(storage)?;
            if let Some((id, previous, bytes, session)) = old {
                if id != operation {
                    return Err(expired());
                }
                if previous != credential_hash {
                    return Err(Error::new(
                        409,
                        "idempotency_conflict",
                        "This login key was used with another credential.",
                        "Repeat the original login or use a new key.",
                    ));
                }
                self.session(self.db.pool(), &session).await?;
                return Ok((200, self.open(&operation, &bytes)?));
            }
            match give_up {
                None => {
                    let mine = sqlx::query("INSERT INTO account_exchanges(id,credential_hash) VALUES($1,$2) ON CONFLICT DO NOTHING")
                        .bind(&operation)
                        .bind(&credential_hash)
                        .execute(self.db.pool())
                        .await
                        .map_err(storage)?
                        .rows_affected();
                    if mine == 1 {
                        break;
                    }
                    give_up = Some(Instant::now() + SAME_LOGIN);
                }
                Some(at) if Instant::now() >= at => {
                    let asked: Option<String> = sqlx::query_scalar(
                        "SELECT credential_hash FROM account_exchanges WHERE id=$1",
                    )
                    .bind(&operation)
                    .fetch_optional(self.db.pool())
                    .await
                    .map_err(storage)?;
                    // Whoever asked has given up by now. The same key gets the same sign-in.
                    if repeat && asked.as_ref() == Some(&credential_hash) {
                        break;
                    }
                    return Err(Error::new(
                        409,
                        "login_outcome_unknown",
                        "The previous Accounts exchange has no saved result.",
                        "Keep your existing session. Obtain a fresh short-lived token or start a new browser sign-in.",
                    ));
                }
                Some(_) => {}
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let started = now();
        let value = self
            .upstream(
                self.request(reqwest::Method::POST, "/v1/oauth/token")
                    .header("Idempotency-Key", key)
                    .form(form),
            )
            .await;
        let value = match value {
            // Two requests may repeat it at the same moment. Accounts then refuses one of them.
            Err(error) if give_up.is_some() => {
                return self.receipt(&operation).await?.ok_or(error);
            }
            value => value?,
        };
        let session = Self::tokens(&value, started)?;
        let token = format!("ting_{}", secret());
        let id = Self::session_id(&token)?;
        let response = json!({"session_token":token,"expires_at":iso(session.expires),"identity":{"uuid":session.uuid,"id":session.id,"kind":session.kind}});
        let encrypted = self.seal(&id, &session)?;
        let receipt = self.seal(&operation, &response)?;
        let mut tx = self.db.begin().await?;
        sqlx::query("INSERT INTO account_sessions(id,payload,accounts) VALUES($1,$2,$3)")
            .bind(&id)
            .bind(encrypted)
            .bind(&self.accounts)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        let saved = sqlx::query(
            "INSERT INTO account_logins(id,credential_hash,response,session) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
        )
        .bind(&operation)
        .bind(&credential_hash)
        .bind(receipt)
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(storage)?
        .rows_affected();
        if saved == 0 {
            // Another request repeated the exchange too, and saved this sign-in first.
            tx.rollback().await.map_err(storage)?;
            return self.receipt(&operation).await?.ok_or_else(unavailable);
        }
        tx.commit().await.map_err(storage)?;
        Ok((201, response))
    }
    pub async fn me(&self, p: &Principal) -> Result<Value> {
        let s = self.session(self.db.pool(), &p.session).await?;
        Ok(
            json!({"authenticated":true,"uuid":s.uuid,"id":s.id,"kind":s.kind,"expires_at":iso(s.expires)}),
        )
    }
    /// Ends a sign-in on all copies. Afterwards `end_session` takes it from hooks and receivers,
    /// and `revoke` tells Accounts.
    pub async fn sign_out(&self, id: &str) -> Result<()> {
        sqlx::query(concat!(
            "UPDATE account_sessions SET revoked=true,revoke_pending=true,revoke_after=",
            epoch!(),
            "+60 WHERE id=$1"
        ))
        .bind(id)
        .execute(self.db.pool())
        .await
        .map_err(storage)?;
        Ok(())
    }
    pub async fn revoke(&self, id: &str) -> Result<()> {
        let bytes: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT payload FROM account_sessions WHERE id=$1 AND revoke_pending AND accounts=$2",
        )
        .bind(id)
        .bind(&self.accounts)
        .fetch_optional(self.db.pool())
        .await
        .map_err(storage)?;
        if let Some(bytes) = bytes {
            let s: Session = self.open(id, &bytes)?;
            // Without a key. `retry_revocations` repeats it.
            self.upstream_once(
                self.request(reqwest::Method::POST, "/v1/oauth/revoke")
                    .form(&[("token", &s.refresh)]),
            )
            .await?;
            sqlx::query("UPDATE account_sessions SET revoke_pending=false WHERE id=$1")
                .bind(id)
                .execute(self.db.pool())
                .await
                .map_err(storage)?;
        }
        Ok(())
    }
    /// Tells Accounts about sign-outs that it has not confirmed. Each one is first moved a minute
    /// ahead, so that no other copy asks at the same time.
    pub async fn retry_revocations(&self) {
        for _ in 0..100 {
            let next: std::result::Result<Option<String>, _> = sqlx::query_scalar(concat!(
                "UPDATE account_sessions SET revoke_after=",
                epoch!(),
                "+60 WHERE id=(SELECT id FROM account_sessions WHERE revoke_pending AND accounts=$1 AND revoke_after<=",
                epoch!(),
                " ORDER BY revoke_after LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING id"
            ))
            .bind(&self.accounts)
            .fetch_optional(self.db.pool())
            .await;
            let Ok(Some(id)) = next else { return };
            let _ = self.revoke(&id).await;
        }
    }
    pub async fn resolve_account(&self, account: &str) -> Result<String> {
        let path = if uuid::Uuid::parse_str(account).is_ok() {
            format!("/v1/accounts/{account}")
        } else if v::actor_kind(account).is_some() {
            format!("/v1/accounts/by-id/{account}")
        } else {
            return Err(Error::invalid("Use an account UUID or c:/si: identity."));
        };
        let value = self
            .upstream(self.request(reqwest::Method::GET, &path))
            .await?;
        let (uuid, _, _) = identity(&value)?;
        if value["status"] != "active" {
            return Err(forbidden());
        }
        Ok(uuid.into())
    }
    pub async fn apps(&self, p: &Principal) -> Result<Value> {
        let mut rows = Vec::new();
        let mut offset = 0u64;
        let mut total = None;
        loop {
            let value = self
                .upstream(
                    self.http
                        .get(format!("{}/v1/apps", self.apps_url))
                        .query(&[("limit", 100u64), ("offset", offset)]),
                )
                .await?;
            let items = value["items"].as_array().ok_or_else(unavailable)?;
            let total = *total.get_or_insert(value["total"].as_u64().ok_or_else(unavailable)?);
            for item in items {
                let app = item["app_id"]
                    .as_str()
                    .filter(|s| v::app_id(s))
                    .ok_or_else(unavailable)?;
                let can_manage = item["authors"]
                    .as_array()
                    .is_some_and(|authors| authors.iter().any(|author| author["uuid"] == p.id));
                rows.push(json!({"app_id":app,"name":item["name"].as_str().unwrap_or(app),"can_manage_tings":can_manage}));
            }
            offset += items.len() as u64;
            if offset >= total {
                break;
            }
            if items.is_empty() {
                return Err(unavailable());
            }
        }
        Ok(json!({"items":rows}))
    }
    pub async fn permission(&self, p: &Principal, app: &str, write: bool) -> Result<()> {
        if !v::app_id(app) {
            return Err(Error::invalid("Invalid app ID."));
        }
        if write {
            let value = self
                .upstream(
                    self.http
                        .get(format!("{}/v1/apps/{app}/authors", self.apps_url)),
                )
                .await?;
            if !value["items"]
                .as_array()
                .is_some_and(|authors| authors.iter().any(|a| a["uuid"] == p.id))
            {
                return Err(forbidden());
            }
        }
        Ok(())
    }
    async fn verified(&self, headers: &HeaderMap, path: &str) -> Result<Value> {
        let token = headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .filter(|s| s.starts_with("sap_") && s.len() <= 8192)
            .ok_or_else(forbidden)?;
        let value = self
            .upstream(
                self.request(reqwest::Method::POST, "/v1/proofs/verify")
                    .json(&json!({"proof_token":token})),
            )
            .await?;
        let scope = match path {
            "/v1/tings" | "/v1/tings/batch" => "tings.send",
            "/v1/subscriptions" => "subscriptions.register",
            "/v1/subscriptions/query" => "subscriptions.read",
            "/v1/subscriptions/revoke" => "subscriptions.revoke",
            "/v1/sent/query" => "tings.read",
            "/v1/sent/read" => "tings.read.update",
            "/v1/app-types/register" => "types.manage",
            _ => return Err(forbidden()),
        };
        if value["valid"] != true
            || value["receiving_app"]["app_id"] != self.app_id
            || timestamp(&value["expires_at"])? <= now()
            || !value["scopes"]
                .as_array()
                .is_some_and(|scopes| scopes.iter().any(|s| s == scope))
            || !value["issuing_app"]["app_id"]
                .as_str()
                .is_some_and(v::app_id)
        {
            return Err(forbidden());
        }
        Ok(value)
    }
    /// The proof of an app that acts for somebody, and that person's current c:/si: identity.
    pub async fn proof(
        &self,
        headers: &HeaderMap,
        path: &str,
        _raw: &[u8],
    ) -> Result<(Proof, String)> {
        let value = self.verified(headers, path).await?;
        if value["kind"] != "user_verification" {
            return Err(forbidden());
        }
        let (uuid, id, _) = identity(&value["user"])?;
        let proof = Proof {
            context: "accounts".into(),
            app_id: value["issuing_app"]["app_id"].as_str().unwrap().into(),
            actor_id: uuid.into(),
            expires_at: timestamp(&value["expires_at"])?,
        };
        Ok((proof, id.into()))
    }
    pub async fn app_authority(
        &self,
        headers: &HeaderMap,
        path: &str,
        _raw: &[u8],
        body: &Value,
    ) -> Result<AppAuthority> {
        let value = self.verified(headers, path).await?;
        if value["kind"] != "app_verification" {
            return Err(forbidden());
        }
        let app = value["issuing_app"]["app_id"].as_str().unwrap();
        if body.get("app_id").is_some_and(|v| v != app)
            || body
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| !self.prefixes.owns(app, t).unwrap_or(false))
        {
            return Err(forbidden());
        }
        Ok(AppAuthority {
            context: "accounts".into(),
            app_id: app.into(),
            expires_at: timestamp(&value["expires_at"])?,
        })
    }
    pub fn webhook(&self, headers: &HeaderMap, raw: &[u8]) -> Result<Value> {
        use hmac::{Hmac, Mac};
        let secret = std::env::var("TING_ACCOUNTS_WEBHOOK_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or_else(unavailable)?;
        let timestamp = headers
            .get("x-accounts-timestamp")
            .and_then(|h| h.to_str().ok())
            .ok_or_else(forbidden)?;
        let seconds = timestamp.parse::<i64>().map_err(|_| forbidden())?;
        if now().abs_diff(seconds) > 300 {
            return Err(forbidden());
        }
        let signatures = headers
            .get("x-accounts-signature")
            .and_then(|h| h.to_str().ok())
            .ok_or_else(forbidden)?;
        let mut mac =
            <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).map_err(|_| unavailable())?;
        mac.update(timestamp.as_bytes());
        mac.update(b".");
        mac.update(raw);
        let verified = signatures
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter_map(|s| s.strip_prefix("v1="))
            .filter_map(|s| hex::decode(s).ok())
            .any(|bytes| mac.clone().verify_slice(&bytes).is_ok());
        if !verified {
            return Err(forbidden());
        }
        let event = v::parse(raw, 1024 * 1024)?;
        if event["app_id"] != self.app_id
            || event["event_id"].as_str()
                != headers
                    .get("x-accounts-event-id")
                    .and_then(|h| h.to_str().ok())
            || event["type"].as_str()
                != headers
                    .get("x-accounts-event-type")
                    .and_then(|h| h.to_str().ok())
        {
            return Err(forbidden());
        }
        // Introspection supplies live identity/revocation on every request; repeated events are harmless.
        Ok(json!({"accepted":true}))
    }
}
