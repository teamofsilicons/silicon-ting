//! The Ting backend. `serve` answers requests and may run as several copies on one database;
//! `migrate` prepares the database before a new version starts.
#[macro_use]
mod db;
#[cfg(test)]
#[macro_use]
mod testing;
mod auth;
#[cfg(test)]
mod browser_tests;
mod copies;
#[cfg(test)]
mod copies_tests;
mod error;
mod namespaces;
#[cfg(test)]
mod sign_in_tests;
mod store;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod upstream_tests;
mod validation;
mod ws;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, RawQuery, State, WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use error::{Error, Result};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{
    collections::{BTreeSet, HashMap},
    env,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use subtle::ConstantTimeEq;
use ting_client::endpoints::{
    ACCOUNTS_BACKEND, APPS_BACKEND, Endpoint, Saved, TING_BACKEND, TING_PAGES, refuse_removed_names,
};
use validation as v;

#[derive(Clone)]
pub struct Config {
    pub type_prefix_aliases: namespaces::Prefixes,
    pub encryption_key: String,
    pub accounts_url: String,
    pub accounts_app_id: String,
    pub accounts_app_secret: String,
    pub apps_url: String,
    pub frontend_origin: String,
    pub public_origin: String,
    pub browser_origins: Vec<String>,
    pub repository_url: String,
    pub docs_url: String,
    pub rust_package: String,
    /// How long a stopping copy keeps serving, until the load balancer sends nobody any more.
    pub drain: Duration,
    /// How long an answer of Accounts about a sign-in is used while Ting does not hear of sign-outs.
    /// One takes this long at most then.
    pub remember_sign_ins: Duration,
}
/// The most bytes that one ting to send can have.
const SEND_LIMIT: usize = 256 * 1024;
const REMEMBER_SIGN_INS: Duration = Duration::from_secs(180);
/// The longest that stopping takes, with `drain`.
const STOP_WITHIN: Duration = Duration::from_secs(24);
/// The addresses this server uses; see `ting_client::endpoints` for how each one is chosen.
const ADDRESSES: [&Endpoint; 4] = [&TING_BACKEND, &TING_PAGES, &ACCOUNTS_BACKEND, &APPS_BACKEND];
fn command() -> clap::Command {
    clap::Command::new("ting-server")
        .about(
            "The Ting backend. Secrets and storage are set in the environment; see .env.example.",
        )
        .version(env!("CARGO_PKG_VERSION"))
        .subcommand(clap::Command::new("serve").about("Answers requests. This is also the default"))
        .subcommand(clap::Command::new("migrate").about(
            "Creates or updates the tables in DATABASE_URL. Run it before `serve` of a new version",
        ))
        .args(ADDRESSES.map(|endpoint| {
            clap::Arg::new(endpoint.name)
                .long(endpoint.name)
                .value_name("URL")
                .global(true)
                .help(format!(
                    "Overrides {}, then `ting config set {}`, then {}",
                    endpoint.env, endpoint.name, endpoint.default
                ))
        }))
}
fn required(k: &str) -> anyhow::Result<String> {
    let s = env::var(k).map_err(|_| anyhow::anyhow!("{k} is required"))?;
    anyhow::ensure!(!s.is_empty(), "{k} must not be empty");
    Ok(s)
}
/// A whole number from the environment.
fn number(k: &str, default: u32, allowed: std::ops::RangeInclusive<u32>) -> anyhow::Result<u32> {
    let Some(s) = env::var(k).ok().filter(|s| !s.is_empty()) else {
        return Ok(default);
    };
    s.parse()
        .ok()
        .filter(|n| allowed.contains(n))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{k} must be a number from {} to {}",
                allowed.start(),
                allowed.end()
            )
        })
}
fn type_prefix_aliases() -> anyhow::Result<namespaces::Prefixes> {
    namespaces::Prefixes::parse(
        &env::var("TING_TYPE_PREFIX_ALIASES").unwrap_or_else(|_| "{}".into()),
    )
}
fn database() -> anyhow::Result<db::Db> {
    anyhow::ensure!(
        env::var_os("TING_DATABASE_PATH").is_none(),
        "TING_DATABASE_PATH is no longer used: copy that SQLite file into Postgres with `ting-move-data`, remove the setting and set DATABASE_URL."
    );
    db::Db::new(
        &required("DATABASE_URL")?,
        number("TING_DATABASE_CONNECTIONS", 5, 2..=100)?,
    )
}
impl Config {
    fn load(flags: &clap::ArgMatches, saved: &Saved) -> anyhow::Result<Self> {
        let address = |endpoint: &Endpoint| -> anyhow::Result<String> {
            let flag = flags.get_one::<String>(endpoint.name).map(String::as_str);
            let address = endpoint.resolve(flag, saved)?;
            tracing::info!(name=endpoint.name,url=%address.url,source=address.source,"address");
            Ok(address.url)
        };
        let public_origin = address(&TING_BACKEND)?;
        let frontend_origin = address(&TING_PAGES)?;
        let browser_origins =
            browser_origins(&env::var("TING_BROWSER_ORIGINS").unwrap_or_default())?;
        Ok(Self {
            type_prefix_aliases: type_prefix_aliases()?,
            encryption_key: required("TING_ENCRYPTION_KEY")?,
            accounts_url: address(&ACCOUNTS_BACKEND)?,
            accounts_app_id: "ting".into(),
            accounts_app_secret: required("TING_ACCOUNTS_APP_SECRET")?,
            apps_url: address(&APPS_BACKEND)?,
            docs_url: format!("{frontend_origin}/docs"),
            frontend_origin,
            public_origin,
            browser_origins,
            repository_url: "https://github.com/teamofsilicons/silicon-ting".into(),
            rust_package: "silicon-ting-client".into(),
            drain: Duration::from_secs(number("TING_DRAIN_SECONDS", 5, 0..=15)?.into()),
            remember_sign_ins: REMEMBER_SIGN_INS,
        })
    }
}
fn browser_origin(s: &str) -> anyhow::Result<String> {
    let u = url::Url::parse(s)?;
    anyhow::ensure!(
        u.host_str().is_some_and(|host| !host.contains('*'))
            && (u.scheme() == "https"
                || (u.scheme() == "http"
                    && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
            && u.username().is_empty()
            && u.password().is_none()
            && u.path() == "/"
            && u.query().is_none()
            && u.fragment().is_none(),
        "Configured origins must be HTTPS with no path (HTTP permitted on loopback)"
    );
    Ok(u.origin().ascii_serialization())
}
fn browser_origins(s: &str) -> anyhow::Result<Vec<String>> {
    if s.trim().is_empty() {
        return Ok(Vec::new());
    }
    s.split(',').map(|s| browser_origin(s.trim())).collect()
}
pub struct App {
    pub config: Config,
    pub db: db::Db,
    pub auth: auth::Auth,
    pub store: store::Store,
    pub hub: ws::Hub,
    pub copy: copies::Copy,
    pub stopping: AtomicBool,
    /// This database is a practice copy: nothing is handed out, and no timer sends or deletes.
    pub practice: bool,
}
pub type Shared = Arc<App>;
impl App {
    /// Registers this copy in the database. `copies::start` keeps it registered.
    pub async fn new(config: Config, db: db::Db) -> anyhow::Result<Shared> {
        let practice = db.is_practice().await?;
        if practice {
            tracing::warn!("this is a practice copy: it sends nothing and cleans nothing");
        }
        Ok(Arc::new(Self {
            practice,
            auth: auth::Auth::new(&config, db.clone())?,
            store: store::Store::new(&config.type_prefix_aliases),
            hub: ws::Hub::default(),
            copy: copies::Copy::register(&db).await?,
            stopping: AtomicBool::new(false),
            config,
            db,
        }))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();
    let flags = command().get_matches();
    if flags.subcommand_name() == Some("migrate") {
        return migrate(&database()?, &type_prefix_aliases()?).await;
    }
    let stop = stop_signal()?;
    refuse_removed_names()?;
    let db = database()?;
    let config = Config::load(&flags, &Saved::load()?)?;
    db.require_migrated().await?;
    store::Store::new(&config.type_prefix_aliases)
        .check_prefixes(&db)
        .await?;
    let app = App::new(config, db).await?;
    let bind = env::var("TING_BIND").unwrap_or("127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind,"ting server listening");
    serve(app, listener, stop).await
}
async fn migrate(db: &db::Db, prefixes: &namespaces::Prefixes) -> anyhow::Result<()> {
    db.migrate().await?;
    let mut tx = db.begin().await?;
    store::Store::new(prefixes).claim_prefixes(&mut tx).await?;
    tx.commit().await?;
    tracing::info!("the database is ready");
    Ok(())
}
/// Ends with Ctrl-C, or with SIGTERM from whatever runs this program. Counts from this call on.
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    #[cfg(unix)]
    let mut terminate = {
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::terminate())?
    };
    Ok(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    })
}
async fn serve(
    app: Shared,
    listener: tokio::net::TcpListener,
    stop: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let timers = copies::start(&app);
    let (quit, mut quitting) = tokio::sync::watch::channel(false);
    let service = router(app.clone());
    let mut server = tokio::spawn(async move {
        axum::serve(listener, service)
            .with_graceful_shutdown(async move {
                let _ = quitting.wait_for(|quit| *quit).await;
            })
            .await
    });
    tokio::select! {
        ended = &mut server => {
            ended??;
            anyhow::bail!("The server stopped listening");
        }
        () = stop => {}
    }
    let deadline = tokio::time::Instant::now() + STOP_WITHIN;
    tracing::info!("stopping");
    app.stopping.store(true, Ordering::SeqCst);
    tokio::time::sleep(app.config.drain).await;
    quit.send_replace(true);
    let finished = tokio::time::timeout_at(deadline, async {
        tokio::join!(&mut server, app.hub.close_slowly(Duration::from_secs(4)))
    })
    .await;
    if finished.is_err() {
        tracing::warn!("some requests or connections did not end in time");
    }
    drop(timers);
    let _ = tokio::time::timeout(Duration::from_secs(1), app.copy.leave(&app.db)).await;
    tracing::info!("stopped");
    Ok(())
}
/// Whether this copy can work now. Accounts does not matter here: when it is slow, no copy is
/// better than another.
async fn ready(State(app): State<Shared>) -> Response {
    let ready = !app.stopping.load(Ordering::SeqCst) && app.db.answers().await;
    let (status, text) = if ready {
        (200, "ready")
    } else {
        (503, "not_ready")
    };
    response(status, json!({"status":text,"service":"ting"}))
}
/// The program runs. It asks nobody.
async fn alive() -> Json<Value> {
    Json(json!({"status":"ok","service":"ting","version":env!("CARGO_PKG_VERSION")}))
}
fn router(app: Shared) -> Router {
    Router::new()
        .route("/healthz", get(alive))
        // The same answer for people and tools. No counts: it is public.
        .route("/health", get(alive))
        .route("/readyz", get(ready))
        .route("/v1/ws", get(upgrade))
        .route("/v1/{*path}", any(http))
        .fallback(|| async { Error::not_found() })
        .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), request_id))
        .with_state(app)
}
async fn request_id(
    State(app): State<Shared>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let browser_origin = request.headers().get("origin").cloned();
    let public_catalog = request
        .uri()
        .path()
        .strip_prefix("/v1/apps/")
        .and_then(|path| path.strip_suffix("/types"))
        .is_some_and(v::app_id)
        && (request.method() == Method::GET
            || (request.method() == Method::OPTIONS
                && request
                    .headers()
                    .get("access-control-request-method")
                    .is_some_and(|method| method == "GET")));
    let allowed = if public_catalog {
        Ok(())
    } else {
        origin(&app, request.headers())
    };
    let permitted = allowed.is_ok();
    let mut response = match allowed {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    };
    response
        .headers_mut()
        .insert("Cache-Control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .append("Vary", HeaderValue::from_static("Origin"));
    if let Some(origin) = browser_origin.filter(|_| permitted) {
        response.headers_mut().insert(
            "Access-Control-Allow-Origin",
            if public_catalog {
                HeaderValue::from_static("*")
            } else {
                origin
            },
        );
        if public_catalog {
            response.headers_mut().insert(
                "Access-Control-Allow-Methods",
                HeaderValue::from_static("GET,OPTIONS"),
            );
        } else {
            response.headers_mut().insert(
                "Access-Control-Allow-Credentials",
                HeaderValue::from_static("true"),
            );
        }
        response.headers_mut().insert(
            "Access-Control-Expose-Headers",
            HeaderValue::from_static("Ting-Request-Id"),
        );
    }
    response.headers_mut().insert(
        "Ting-Request-Id",
        HeaderValue::from_str(&store::id("req")).unwrap(),
    );
    response
}
pub fn token(headers: &HeaderMap) -> Result<String> {
    if let Some(h) = headers.get("authorization") {
        return h
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("Bearer "))
            .filter(|s| !s.is_empty())
            .map(String::from)
            .ok_or_else(unauth);
    }
    cookie(headers, "ting_session").ok_or_else(unauth)
}
fn cookies(headers: &HeaderMap) -> impl Iterator<Item = (&str, &str)> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
}
fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    cookies(headers).find_map(|(k, v)| (k == name).then(|| v.to_owned()))
}
fn unauth() -> Error {
    Error::new(
        401,
        "authentication_required",
        "A valid Ting session is required.",
        "Sign in through Silicon Accounts or run ting login with a Ting-bound short-lived token.",
    )
}
fn query(raw: Option<String>) -> Result<Value> {
    let mut map = serde_json::Map::new();
    if let Some(raw) = raw {
        for (k, val) in url::form_urlencoded::parse(raw.as_bytes()) {
            if map.contains_key(k.as_ref()) {
                return Err(Error::invalid(
                    "Repeated query parameters are not supported.",
                ));
            }
            let value = if matches!(k.as_ref(), "read" | "silent") {
                match val.as_ref() {
                    "true" => true.into(),
                    "false" => false.into(),
                    _ => {
                        return Err(Error::invalid(
                            "Boolean query values must be true or false.",
                        ));
                    }
                }
            } else if k == "limit" {
                Value::Number(
                    val.parse::<u64>()
                        .map_err(|_| Error::invalid("limit must be an integer from 1 to 100."))?
                        .into(),
                )
            } else {
                val.into_owned().into()
            };
            map.insert(k.into_owned(), value);
        }
    }
    Ok(map.into())
}
fn response(status: u16, value: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), Json(value)).into_response()
}
fn header<'a>(h: &'a HeaderMap, k: &str) -> Result<&'a str> {
    h.get(k)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 200 && !s.chars().any(char::is_control))
        .ok_or_else(|| Error::invalid(format!("A nonempty {k} header is required.")))
}
fn origin(app: &App, h: &HeaderMap) -> Result<()> {
    if let Some(o) = h.get("origin")
        && (o.to_str().ok() != Some(&app.config.frontend_origin)
            && o.to_str().ok() != Some(&app.config.public_origin)
            && !app
                .config
                .browser_origins
                .iter()
                .any(|allowed| o.to_str().ok() == Some(allowed))
            || h.get_all("origin").iter().count() != 1)
    {
        return Err(Error::new(
            403,
            "permission_denied",
            "This browser origin is not permitted.",
            "Use a browser origin explicitly permitted by Ting.",
        ));
    }
    Ok(())
}
async fn http(
    State(app): State<Shared>,
    Path(path): Path<String>,
    RawQuery(raw): RawQuery,
    method: Method,
    headers: HeaderMap,
    bytes: std::result::Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Result<Response> {
    let bytes = bytes.map_err(|rejection| {
        Error::new(
            rejection.status().as_u16(),
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                "payload_too_large"
            } else {
                "invalid_input"
            },
            "The request body could not be read within the 1 MiB limit.",
            "Send a complete request no larger than 1 MiB.",
        )
    })?;
    if path == "accounts/webhook" && method == Method::POST {
        return Ok(response(200, app.auth.webhook(&headers, &bytes)?));
    }
    if method == Method::OPTIONS {
        let mut r = StatusCode::NO_CONTENT.into_response();
        if headers.contains_key("origin") {
            r.headers_mut().insert(
                "Access-Control-Allow-Methods",
                HeaderValue::from_static("GET,POST,PUT,PATCH,DELETE,OPTIONS"),
            );
            r.headers_mut().insert(
                "Access-Control-Allow-Headers",
                HeaderValue::from_static(
                    "Content-Type,Authorization,Idempotency-Key,X-Ting-Timezone",
                ),
            );
            // The site calls from its own address, so browsers ask before most requests. They
            // remember the answer for two hours, the longest that Chrome allows.
            r.headers_mut()
                .insert("Access-Control-Max-Age", HeaderValue::from_static("7200"));
        }
        return Ok(r);
    }
    if !bytes.is_empty()
        && !headers
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|s| s.split(';').next() == Some("application/json"))
    {
        return Err(Error::invalid(
            "Requests with a body require Content-Type: application/json.",
        ));
    }
    if cookie(&headers, "ting_session").is_some()
        && method != Method::GET
        && headers.get("authorization").is_none()
        && !headers.contains_key("origin")
    {
        return Err(Error::new(
            403,
            "permission_denied",
            "Browser mutations require a permitted Origin.",
            "Make this request from a browser origin explicitly permitted by Ting.",
        ));
    }
    let mut f = query(raw)?;
    let parts: Vec<_> = path.split('/').collect();
    let mut b = if bytes.is_empty() {
        json!({})
    } else {
        v::parse(
            &bytes,
            if path == "tings" {
                SEND_LIMIT
            } else {
                1024 * 1024
            },
        )?
    };
    if path == "accounts" && method == Method::GET {
        return Ok(response(
            200,
            json!({"app_id":app.config.accounts_app_id,"accounts_backend_url":app.config.accounts_url,"api_version":"v1","repository_url":app.config.repository_url,"docs_url":app.config.docs_url,"rust_package":app.config.rust_package}),
        ));
    }
    if path == "session/login" && method == Method::GET {
        return browser_login(&app, &headers, &f).await;
    }
    if path == "session/callback" && method == Method::GET {
        return browser_callback(&app, &headers, &f).await;
    }
    if path == "session" && method == Method::POST {
        v::fields(&b, &["slt"], &["slt"])?;
        let timezone = headers
            .get("x-ting-timezone")
            .map(|value| {
                let timezone = value
                    .to_str()
                    .map_err(|_| Error::invalid("Invalid time zone header."))?;
                timezone
                    .parse::<chrono_tz::Tz>()
                    .map_err(|_| Error::invalid("Time zone must be an IANA name."))?;
                Ok::<_, Error>(timezone)
            })
            .transpose()?;
        let (status, result) = app
            .auth
            .login(
                v::string(&b, "slt", 16384)?,
                header(&headers, "Idempotency-Key")?,
                &headers,
            )
            .await?;
        if let Some(timezone) = timezone {
            let account = v::string(&result["identity"], "uuid", 255)?;
            transaction!(app.db, |tx| app
                .store
                .initialize_timezone(&mut tx, "accounts", account, timezone)
                .await)?;
        }
        let mut r = response(status, result.clone());
        r.headers_mut()
            .insert("Set-Cookie", session_cookie(&result)?);
        r.headers_mut()
            .insert("Cache-Control", HeaderValue::from_static("no-store"));
        return Ok(r);
    }
    if let ("GET", ["apps", aid, "types"]) = (method.as_str(), parts.as_slice()) {
        if !v::app_id(aid) {
            return Err(Error::invalid("Invalid app ID."));
        }
        v::fields(&f, &["limit", "cursor"], &[])?;
        v::filters(&f)?;
        let binding = format!("public:types:{aid}");
        let page = transaction!(app.db, |tx| {
            let rows = app.store.types_for_app(&mut tx, aid).await?;
            app.store.page(&mut tx, rows, &binding, &f, false).await
        })?;
        return Ok(response(200, page));
    }
    if method == Method::POST
        && [
            "tings",
            "tings/batch",
            "subscriptions",
            "subscriptions/query",
            "subscriptions/revoke",
            "sent/query",
            "sent/read",
        ]
        .contains(&path.as_str())
    {
        return app_call(&app, &headers, &format!("/v1/{path}"), &bytes, &b)
            .await
            .map(|(s, v)| response(s, v));
    }
    if path == "session" && method == Method::DELETE {
        // Possession can revoke this exact opaque session even when Silicon Accounts access is
        // inactive; durable cleanup must not depend on live login authority.
        let id = auth::Auth::session_id(&token(&headers)?)?;
        let signed_out = app.auth.sign_out(&id).await;
        transaction!(app.db, |tx| app
            .store
            .end_session(&mut tx, &id, None, "session_expired")
            .await)?;
        signed_out?;
        // If Accounts does not answer, a timer asks again.
        let _ = app.auth.revoke(&id).await;
        let mut r = response(200, json!({"authenticated":false}));
        r.headers_mut().insert(
            "Set-Cookie",
            HeaderValue::from_static(
                "ting_session=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0",
            ),
        );
        return Ok(r);
    }
    if let ("POST", ["apps", aid, "types"]) = (method.as_str(), parts.as_slice())
        && headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|s| s.starts_with("Bearer sap_"))
    {
        let authority = app
            .auth
            .app_authority(&headers, "/v1/app-types/register", &bytes, &b)
            .await?;
        let (status, body) = transaction!(app.db, |tx| {
            app.auth.check_app(&authority)?;
            app.store
                .register_app_type(&mut tx, &authority, aid, &b)
                .await
        })?;
        return Ok(response(status, body));
    }
    let p = app.auth.authenticate(&token(&headers)?, &headers).await?;
    if let Some(timezone) = headers.get("x-ting-timezone") {
        let timezone = timezone
            .to_str()
            .map_err(|_| Error::invalid("Invalid time zone header."))?;
        transaction!(app.db, |tx| {
            app.auth.check_session(&mut tx, &p).await?;
            app.store
                .initialize_timezone(&mut tx, &p.context, &p.id, timezone)
                .await
        })?;
    }
    if path == "me" && method == Method::GET {
        return Ok(response(200, app.auth.me(&p).await?));
    }
    if path == "preferences" {
        for value in [&mut f, &mut b] {
            if let Some(sender) = value.get("from").and_then(Value::as_str) {
                // Stored sender rules remain editable after that account becomes inactive.
                value["from"] = match uuid::Uuid::parse_str(sender) {
                    Ok(id) => id.to_string(),
                    Err(_) => app.auth.resolve_account(sender).await?,
                }
                .into();
            }
        }
    }
    let apps = match (method.as_str(), parts.as_slice()) {
        ("GET", ["apps"]) => Some(app.auth.apps(&p).await?),
        ("POST", ["apps", aid, "types"]) | ("PATCH", ["apps", aid, "types", _]) => {
            app.auth.permission(&p, aid, true).await?;
            None
        }
        ("GET", ["subscriptions"]) => {
            v::fields(&f, &["app_id", "for", "limit", "cursor"], &[])?;
            // Accounts named the caller a moment ago; only somebody else has to be looked up.
            if let Some(recipient) = f.get("for").and_then(Value::as_str)
                && recipient != p.id
                && app.auth.me(&p).await?["id"] != recipient
                && app.auth.resolve_account(recipient).await? != p.id
            {
                return Err(Error::not_found());
            }
            None
        }
        _ => None,
    };
    let request = Request {
        method: method.as_str(),
        parts: &parts,
        headers: &headers,
        filters: &f,
        body: &b,
        apps: apps.as_ref(),
        binding: format!("{}:{}:{}", p.context, p.id, path),
    };
    let (status, out) = transaction!(app.db, |tx| signed_in(&app, &mut tx, &p, &request).await)?;
    Ok(response(status, out))
}
/// A request of somebody who signed in, after everything that Accounts and Apps had to say.
struct Request<'a> {
    method: &'a str,
    parts: &'a [&'a str],
    headers: &'a HeaderMap,
    filters: &'a Value,
    body: &'a Value,
    apps: Option<&'a Value>,
    binding: String,
}
/// Answers such a request inside one transaction.
async fn signed_in(
    app: &App,
    tx: &mut PgConnection,
    p: &auth::Principal,
    request: &Request<'_>,
) -> Result<(u16, Value)> {
    let Request {
        method,
        parts,
        headers,
        filters: f,
        body: b,
        apps,
        binding,
    } = request;
    let (store, ctx) = (&app.store, p.context.as_str());
    if matches!((*method, *parts), ("POST" | "PATCH", ["webhooks", ..])) {
        app.auth.hold_session(tx, p).await?;
    } else {
        app.auth.check_session(tx, p).await?;
    }
    match (*method, *parts) {
        ("GET", ["apps"]) => {
            v::fields(f, &["limit", "cursor"], &[])?;
            let rows = apps
                .and_then(|value| value["items"].as_array().cloned())
                .unwrap_or_default();
            Ok((200, store.page(tx, rows, binding, f, false).await?))
        }
        ("POST", ["apps", aid, "types"]) => store.register_type(tx, p, aid, b, None).await,
        ("PATCH", ["apps", aid, "types", typ]) => {
            if !app.config.type_prefix_aliases.owns(aid, typ)? {
                return Err(Error::not_found());
            }
            store.register_type(tx, p, aid, b, Some(typ)).await
        }
        ("GET", ["subscriptions"]) => {
            let rows = store
                .grants(tx, ctx, Some(&p.id), f["app_id"].as_str())
                .await?;
            Ok((200, store.page(tx, rows, binding, f, false).await?))
        }
        ("DELETE", ["subscriptions", sid]) => {
            let (out, recipient) = store.revoke(tx, ctx, sid, Some(&p.id), None).await?;
            store
                .invalidate(tx, ctx, &recipient, "permission_changed")
                .await?;
            Ok((200, out))
        }
        ("PUT", ["subscriptions", sid]) => {
            v::fields(b, &["active"], &["active"])?;
            if b["active"] != true {
                return Err(Error::invalid(
                    "active must be true. DELETE switches an app off.",
                ));
            }
            Ok((200, store.allow(tx, p, sid).await?))
        }
        ("GET" | "PUT", ["subscriptions", sid, "required-delivery"]) => {
            let enabled = if *method == "PUT" {
                v::fields(b, &["enabled"], &["enabled"])?;
                Some(
                    v::optional_bool(b, "enabled")?
                        .ok_or_else(|| Error::invalid("enabled must be a boolean."))?,
                )
            } else {
                v::fields(f, &[], &[])?;
                None
            };
            let out = store.required_delivery(tx, p, sid, enabled).await?;
            if enabled.is_some() {
                store
                    .invalidate(tx, ctx, &p.id, "preference_changed")
                    .await?;
            }
            Ok((200, out))
        }
        ("GET", ["inbox"]) => {
            v::fields(
                f,
                &["app_id", "type", "read", "silent", "limit", "cursor"],
                &[],
            )?;
            let rows = store
                .tings(tx, ctx, Some(&p.id), f["app_id"].as_str(), f)
                .await?;
            Ok((200, store.page(tx, rows, binding, f, true).await?))
        }
        ("GET", ["inbox", mid]) => Ok((200, store.ting(tx, ctx, mid, Some(&p.id), None).await?)),
        ("POST", ["inbox", "read"]) => {
            v::fields(b, &["message_ids"], &["message_ids"])?;
            let ids = v::ids(b, "message_ids", false)?;
            let (out, expired) = store.read(tx, p, &ids).await?;
            if expired {
                store
                    .invalidate(tx, ctx, &p.id, "preference_changed")
                    .await?;
            }
            db::inbox_changed(tx, ctx, &p.id).await?;
            Ok((200, out))
        }
        ("GET", ["preferences"]) => {
            v::fields(
                f,
                &["app_id", "type", "from", "mode", "limit", "cursor"],
                &[],
            )?;
            v::filters(f)?;
            let rows = store.preferences(tx, p, f).await?;
            Ok((200, store.page(tx, rows, binding, f, false).await?))
        }
        ("PUT" | "DELETE", ["preferences"]) => {
            let reset = *method == "DELETE";
            let out = store
                .preference(tx, p, if reset { f } else { b }, reset)
                .await?;
            store
                .invalidate(tx, ctx, &p.id, "preference_changed")
                .await?;
            Ok((200, out))
        }
        ("GET", ["sessions"]) => {
            v::fields(f, &["limit", "cursor"], &[])?;
            v::filters(f)?;
            let rows = store.receiver_sessions(tx, p).await?;
            Ok((200, store.page(tx, rows, binding, f, false).await?))
        }
        ("GET", ["silent-schedule"]) => {
            v::fields(f, &[], &[])?;
            Ok((200, store.silent_schedule(tx, p).await?))
        }
        ("PUT", ["silent-schedule"]) => Ok((200, store.set_silent_schedule(tx, p, b).await?)),
        ("GET", ["webhooks"]) => {
            v::fields(f, &["limit", "cursor"], &[])?;
            let rows = store.hooks(tx, p).await?;
            Ok((200, store.page(tx, rows, binding, f, false).await?))
        }
        ("POST", ["webhooks"]) => {
            v::fields(b, &["receiver_id"], &["receiver_id"])?;
            let recv = v::string(b, "receiver_id", 255)?;
            let key = header(headers, "Idempotency-Key")?;
            if let Some(old) = store.hook_retry(tx, p, key, b).await? {
                return Ok((200, old));
            }
            db::lock_recipients(tx, ctx, &[&p.id]).await?;
            store.authorized(tx, recv, p).await?;
            Ok((201, store.create_hook(tx, p, recv, key, b).await?))
        }
        ("PATCH", ["webhooks", hid]) => {
            v::fields(b, &["receiver_id", "takeover"], &["receiver_id"])?;
            let recv = v::string(b, "receiver_id", 255)?;
            let takeover = v::optional_bool(b, "takeover")?.unwrap_or(false);
            db::lock_recipients(tx, ctx, &[&p.id]).await?;
            store.authorized(tx, recv, p).await?;
            store
                .bind(tx, p, recv, &[hid.to_string()], true, takeover)
                .await?;
            let out = store
                .hooks(tx, p)
                .await?
                .into_iter()
                .find(|x| x["id"] == *hid)
                .ok_or_else(Error::not_found)?;
            Ok((200, out))
        }
        ("DELETE", ["webhooks", hid]) => {
            store.detach(tx, p, hid).await?;
            Ok((200, json!({"id":hid,"removed":true})))
        }
        _ => Err(Error::not_found()),
    }
}
pub async fn app_call(
    app: &Shared,
    headers: &HeaderMap,
    path: &str,
    bytes: &[u8],
    b: &Value,
) -> Result<(u16, Value)> {
    if path == "/v1/tings/batch" {
        return send_many(app, headers, path, bytes, b).await;
    }
    v::filters(b)?;
    // The proof comes first. Without a good one nobody can make Ting look up an account, which
    // Accounts allows only so often, or learn from the answer whether it exists.
    if path == "/v1/subscriptions" {
        let (proof, handle) = app.auth.proof(headers, path, bytes).await?;
        let known = [&handle, &proof.actor_id].map(|name| (name.clone(), proof.actor_id.clone()));
        let b = &with_accounts(app, b, known.into()).await?;
        return transaction!(app.db, |tx| {
            app.auth.check_proof(&proof)?;
            app.store.subscribe_app(&mut tx, &proof, b).await
        });
    }
    let p = app.auth.app_authority(headers, path, bytes, b).await?;
    let b = &with_accounts(app, b, HashMap::new()).await?;
    transaction!(app.db, |tx| {
        app.auth.check_app(&p)?;
        from_app(app, &mut tx, &p, path, b).await
    })
}
/// The body with the UUIDs of the accounts it names. `known` holds what this request already
/// learned from Accounts, by name, so that it asks about nobody twice.
async fn with_accounts(app: &App, b: &Value, mut known: HashMap<String, String>) -> Result<Value> {
    let mut b = b.clone();
    for field in ["for", "from"] {
        let Some(name) = b.get(field).and_then(Value::as_str) else {
            continue;
        };
        let account = match known.get(name) {
            Some(account) => account.clone(),
            None => {
                let account = app.auth.resolve_account(name).await?;
                known.insert(name.to_owned(), account.clone());
                known.insert(account.clone(), account.clone());
                account
            }
        };
        b[field] = account.into();
    }
    Ok(b)
}
/// Sends 1 to 100 tings of one app. Each gets the answer that a single send would have got.
async fn send_many(
    app: &Shared,
    headers: &HeaderMap,
    path: &str,
    bytes: &[u8],
    b: &Value,
) -> Result<(u16, Value)> {
    v::fields(b, &["tings"], &["tings"])?;
    let tings = b["tings"]
        .as_array()
        .filter(|tings| (1..=100).contains(&tings.len()))
        .ok_or_else(|| Error::invalid("tings must be an array of 1 to 100 sends."))?;
    let p = app.auth.app_authority(headers, path, bytes, b).await?;
    let mut tings: Vec<Result<Value>> = tings
        .iter()
        .map(|ting| {
            v::size(ting.to_string().len(), SEND_LIMIT)?;
            v::filters(ting)?;
            Ok(ting.clone())
        })
        .collect();
    // Everybody they name is looked up once, a few at a time.
    let mut names: BTreeSet<String> = tings
        .iter()
        .flatten()
        .flat_map(|ting| [ting["for"].as_str(), ting["from"].as_str()])
        .flatten()
        .map(str::to_owned)
        .collect();
    let mut accounts = HashMap::new();
    let mut lookups = tokio::task::JoinSet::new();
    loop {
        while lookups.len() < 8
            && let Some(name) = names.pop_first()
        {
            let app = app.clone();
            lookups.spawn(async move {
                let account = app.auth.resolve_account(&name).await;
                (name, account)
            });
        }
        let Some(lookup) = lookups.join_next().await else {
            break;
        };
        let (name, account) =
            lookup.map_err(|_| Error::unavailable("An account could not be looked up."))?;
        accounts.insert(name, account);
    }
    for ting in &mut tings {
        for field in ["for", "from"] {
            let account = match ting {
                Ok(ting) => ting[field].as_str().map(|name| accounts[name].clone()),
                Err(_) => None,
            };
            match (account, &mut *ting) {
                (Some(Ok(account)), Ok(ting)) => ting[field] = account.into(),
                (Some(Err(error)), _) => *ting = Err(error),
                _ => {}
            }
        }
    }
    let good: Vec<Value> = tings.iter().flatten().cloned().collect();
    let mut answers = transaction!(app.db, |tx| {
        app.auth.check_app(&p)?;
        app.store.send_many(&mut tx, &p, &good).await
    })?
    .into_iter();
    let results: Vec<Value> = tings
        .into_iter()
        .map(|ting| match ting.and_then(|_| answers.next().unwrap()) {
            Ok((status, ting)) => json!({"status":status,"ting":ting}),
            Err(error) => json!({"status":error.status,"error":error.body["error"]}),
        })
        .collect();
    Ok((200, json!({"results":results})))
}
/// Answers a request of an app that proved who it is, inside one transaction.
async fn from_app(
    app: &App,
    tx: &mut PgConnection,
    p: &auth::AppAuthority,
    path: &str,
    b: &Value,
) -> Result<(u16, Value)> {
    let (store, ctx) = (&app.store, p.context.as_str());
    match path {
        "/v1/tings" => store.send(tx, p, b).await,
        "/v1/subscriptions/query" => {
            v::fields(b, &["app_id", "for", "limit", "cursor"], &["app_id"])?;
            proof_app(p, b)?;
            let rows = store
                .grants(tx, ctx, b["for"].as_str(), Some(&p.app_id))
                .await?;
            let binding = format!("{ctx}:{}:subscriptions", p.app_id);
            Ok((200, store.page(tx, rows, &binding, b, false).await?))
        }
        "/v1/subscriptions/revoke" => {
            v::fields(b, &["app_id", "id"], &["id"])?;
            if b.get("app_id").is_some() {
                proof_app(p, b)?;
            }
            let (out, recipient) = store
                .revoke(tx, ctx, v::string(b, "id", 255)?, None, Some(&p.app_id))
                .await?;
            store
                .invalidate(tx, ctx, &recipient, "permission_changed")
                .await?;
            Ok((200, out))
        }
        "/v1/sent/read" => {
            let (out, owners) = store.sent_read(tx, p, b).await?;
            for (recipient, expired) in owners {
                if expired {
                    store
                        .invalidate(tx, ctx, &recipient, "preference_changed")
                        .await?;
                }
                db::inbox_changed(tx, ctx, &recipient).await?;
            }
            Ok((200, out))
        }
        "/v1/sent/query" => {
            proof_app(p, b)?;
            let binding = format!("{ctx}:{}:sent", p.app_id);
            if b.get("id").is_some() {
                v::fields(b, &["app_id", "id", "deliveries_cursor"], &["app_id", "id"])?;
                let mid = v::string(b, "id", 255)?;
                let mut t = store.ting(tx, ctx, mid, None, Some(&p.app_id)).await?;
                let mut f = json!({"limit":100});
                if let Some(c) = b.get("deliveries_cursor") {
                    f["cursor"] = c.clone()
                }
                let rows = store.deliveries(tx, mid).await?;
                let binding = format!("{binding}:{mid}:deliveries");
                let page = store.page(tx, rows, &binding, &f, false).await?;
                t["deliveries"] = page["items"].clone();
                if let Some(c) = page.get("next_cursor") {
                    t["deliveries_next_cursor"] = c.clone()
                }
                Ok((200, t))
            } else {
                v::fields(
                    b,
                    &["app_id", "for", "type", "read", "limit", "cursor"],
                    &["app_id"],
                )?;
                v::optional_bool(b, "read")?;
                let rows = store
                    .tings(tx, ctx, b["for"].as_str(), Some(&p.app_id), b)
                    .await?;
                Ok((200, store.page(tx, rows, &binding, b, true).await?))
            }
        }
        _ => Err(Error::not_found()),
    }
}
fn proof_app(p: &auth::AppAuthority, b: &Value) -> Result<()> {
    if v::string(b, "app_id", 255)? != p.app_id {
        return Err(Error::new(
            403,
            "permission_denied",
            "The app must match the verified proof issuer.",
            "Prepare a request for the issuing app.",
        ));
    }
    Ok(())
}
#[derive(serde::Serialize, serde::Deserialize)]
struct BrowserLoginAttempt {
    next: String,
    verifier: String,
    popup_nonce: Option<String>,
    /// The digest of the secret in the cookie of the browser that started. Missing if the version
    /// before this one started the sign-in.
    #[serde(default)]
    browser_hash: Option<String>,
    #[serde(default)]
    finished: bool,
}
/// How many unfinished sign-ins, one for each tab, a browser keeps.
const MAX_LOGIN_COOKIES: usize = 3;
/// Only this address can set a cookie with `__Host-`, not its sibling addresses.
const LOGIN_COOKIE: &str = "__Host-ting_login_";
/// Every sign-in has its own cookie, so that two tabs do not disturb each other.
fn login_cookie_name(state: &str) -> String {
    format!("{LOGIN_COOKIE}{}", &auth::hash(state.as_bytes())[..16])
}
fn login_cookie(name: &str, value: &str, seconds: u32) -> Result<HeaderValue> {
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={seconds}"
    ))
    .map_err(|_| Error::invalid("Invalid cookie."))
}
fn session_cookie(session: &Value) -> Result<HeaderValue> {
    let token = session["session_token"]
        .as_str()
        .ok_or_else(|| Error::unavailable("Missing session token."))?;
    let expiry = session["expires_at"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .ok_or_else(|| Error::unavailable("Missing session expiry."))?;
    let remaining = (expiry.timestamp() - store::now()).max(0);
    HeaderValue::from_str(&format!("ting_session={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={remaining}; Expires={}",expiry.with_timezone(&chrono::Utc).format("%a, %d %b %Y %H:%M:%S GMT")))
        .map_err(|_| Error::unavailable("Invalid session cookie."))
}
async fn browser_login(app: &App, h: &HeaderMap, f: &Value) -> Result<Response> {
    use base64::Engine;
    use sha2::Digest;
    v::fields(f, &["next", "identity_kind", "popup_nonce"], &[])?;
    if f.get("identity_kind").is_some_and(|v| v != "carbon") {
        return Err(Error::invalid(
            "Silicons sign in with a short-lived token from the Silicon Accounts CLI.",
        ));
    }
    let popup_nonce = f.get("popup_nonce").and_then(Value::as_str);
    if popup_nonce.is_some_and(|n| n.len() != 64 || !n.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(Error::invalid("Invalid popup nonce."));
    }
    let next = f.get("next").and_then(Value::as_str).unwrap_or("/");
    if !next.starts_with('/')
        || next.starts_with("//")
        || next.contains('\\')
        || next.chars().any(char::is_control)
    {
        return Err(Error::invalid("next must be a local absolute path."));
    }
    // Unlike the state, this never stands in an address.
    let browser = auth::secret();
    let attempt = BrowserLoginAttempt {
        next: next.into(),
        verifier: auth::secret(),
        popup_nonce: popup_nonce.map(str::to_owned),
        browser_hash: Some(auth::hash(browser.as_bytes())),
        finished: false,
    };
    let mut target = app.auth.sign_in_page().await?;
    let state = app
        .store
        .login_attempt(&app.db, &serde_json::to_string(&attempt)?)
        .await?;
    let callback = format!("{}/v1/session/callback", app.config.public_origin);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(attempt.verifier.as_bytes()));
    target
        .query_pairs_mut()
        .append_pair("app_id", &app.config.accounts_app_id)
        .append_pair("redirect_uri", &callback)
        .append_pair("response_type", "code")
        .append_pair("scope", "profile")
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    let mut r = StatusCode::FOUND.into_response();
    r.headers_mut().insert(
        "Location",
        HeaderValue::from_str(target.as_str()).map_err(|_| Error::invalid("Invalid redirect."))?,
    );
    r.headers_mut().append(
        "Set-Cookie",
        login_cookie(&login_cookie_name(&state), &browser, 600)?,
    );
    // Browsers send the oldest cookie first.
    let waiting: Vec<&str> = cookies(h)
        .map(|(name, _)| name)
        .filter(|name| name.starts_with(LOGIN_COOKIE))
        .collect();
    for oldest in waiting.iter().rev().skip(MAX_LOGIN_COOKIES - 1) {
        r.headers_mut()
            .append("Set-Cookie", login_cookie(oldest, "", 0)?);
    }
    r.headers_mut()
        .insert("Cache-Control", HeaderValue::from_static("no-store"));
    r.headers_mut()
        .insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    Ok(r)
}
async fn browser_callback(app: &App, h: &HeaderMap, f: &Value) -> Result<Response> {
    v::fields(
        f,
        &["code", "state", "error", "error_description"],
        &["state"],
    )?;
    let state = v::string(f, "state", 128)?;
    let saved = app.store.read_login_attempt(&app.db, state).await?;
    let attempt: BrowserLoginAttempt = serde_json::from_str(&saved)?;
    // Reloaded or opened twice: whoever asks goes to the page with the cookies they already have.
    if attempt.finished {
        return signed_in_response(app, &attempt);
    }
    let name = login_cookie_name(state);
    let browser = auth::hash(cookie(h, &name).unwrap_or_default().as_bytes());
    let same_browser = attempt
        .browser_hash
        .as_ref()
        .is_some_and(|expected| browser.as_bytes().ct_eq(expected.as_bytes()).into());
    if !same_browser {
        return Err(Error::invalid(
            "This browser did not start this sign-in, or started it before an update. Start sign-in again.",
        ));
    }
    if f.get("error").is_some() {
        if let Some(nonce) = attempt.popup_nonce.as_deref() {
            return popup_login_response(app, nonce, false);
        }
        return Err(Error::invalid(
            "Accounts sign-in was not completed. Start sign-in again.",
        ));
    }
    let (_, session) = app
        .auth
        .login_code(
            v::string(f, "code", 8192)?,
            state,
            &format!("{}/v1/session/callback", app.config.public_origin),
            &attempt.verifier,
        )
        .await?;
    let finished = BrowserLoginAttempt {
        verifier: String::new(),
        finished: true,
        ..attempt
    };
    let mut r = signed_in_response(app, &finished)?;
    // Only the first to get here hands out the session cookie.
    if app
        .store
        .finish_login_attempt(&app.db, state, &saved, &serde_json::to_string(&finished)?)
        .await?
    {
        r.headers_mut()
            .append("Set-Cookie", session_cookie(&session)?);
        r.headers_mut()
            .append("Set-Cookie", login_cookie(&name, "", 0)?);
    }
    Ok(r)
}
/// Leads to the page where the sign-in began, without any cookie.
fn signed_in_response(app: &App, attempt: &BrowserLoginAttempt) -> Result<Response> {
    if let Some(nonce) = attempt.popup_nonce.as_deref() {
        return popup_login_response(app, nonce, true);
    }
    let mut r = StatusCode::SEE_OTHER.into_response();
    r.headers_mut().insert(
        "Location",
        HeaderValue::from_str(&format!("{}{}", app.config.frontend_origin, attempt.next))
            .map_err(|_| Error::invalid("Invalid redirect."))?,
    );
    r.headers_mut()
        .insert("Cache-Control", HeaderValue::from_static("no-store"));
    r.headers_mut()
        .insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    Ok(r)
}
fn popup_login_response(app: &App, nonce: &str, success: bool) -> Result<Response> {
    let mut target = url::Url::parse(&app.config.frontend_origin)
        .map_err(|_| Error::unavailable("Invalid frontend configuration."))?;
    target
        .query_pairs_mut()
        .append_pair("accounts_popup", "complete")
        .append_pair("nonce", nonce)
        .append_pair("result", if success { "ok" } else { "error" });
    let mut response = StatusCode::SEE_OTHER.into_response();
    response.headers_mut().insert(
        "Location",
        HeaderValue::from_str(target.as_str())
            .map_err(|_| Error::unavailable("Invalid frontend callback."))?,
    );
    response
        .headers_mut()
        .insert("Cache-Control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    Ok(response)
}
async fn upgrade(
    State(app): State<Shared>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let f = query(raw)?;
    v::fields(&f, &["protocol"], &["protocol"])?;
    if f["protocol"] != "v1" {
        return Err(Error::new(
            400,
            "unsupported_protocol",
            "Unsupported WebSocket protocol.",
            "Use protocol=v1.",
        )
        .details(json!({"supported_protocols":["v1"]})));
    }
    let browser =
        if headers.contains_key("authorization") || cookie(&headers, "ting_session").is_some() {
            Some(app.auth.authenticate(&token(&headers)?, &headers).await?)
        } else {
            None
        };
    Ok(ws
        .max_message_size(1024 * 1024)
        .max_frame_size(1024 * 1024)
        .on_upgrade(move |socket| ws::connection(app, socket, browser)))
}

#[cfg(test)]
mod namespace_tests;
