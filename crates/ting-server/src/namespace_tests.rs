use super::*;
use crate::testing::TestDatabase;
use axum::{
    extract::Path,
    routing::{get, post},
};
use std::path::PathBuf;
const ACCOUNT: &str = "11111111-1111-4111-8111-111111111111";
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ting-prefix-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn aliases() -> namespaces::Prefixes {
    namespaces::Prefixes::parse(r#"{"cells":"silicon-cells"}"#).unwrap()
}
fn principal() -> auth::Principal {
    auth::Principal {
        context: "accounts".into(),
        id: ACCOUNT.into(),
        kind: "carbon".into(),
        session: "fixture".into(),
    }
}
fn expiration() -> String {
    (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
}
fn account() -> Value {
    json!({"uuid":ACCOUNT,"id":"c:fixture","kind":"carbon","status":"active"})
}

#[test]
fn prefix_configuration_is_explicit_and_unambiguous() {
    assert!(
        namespaces::Prefixes::default()
            .owns("write", "write.documentShared")
            .unwrap()
    );
    let aliases = aliases();
    assert!(
        aliases
            .owns("silicon-cells", "cells.databaseFailing")
            .unwrap()
    );
    assert!(!aliases.owns("cells", "cells.databaseFailing").unwrap());
    assert!(
        aliases
            .owns("silicon-cells", "cells.database.failing")
            .is_err()
    );
    assert!(
        aliases
            .owns("silicon-cells", "cells.database-failing")
            .is_err()
    );
    for invalid in [
        r#"{"cells":"silicon-cells","cells":"other"}"#,
        r#"{"cells":"silicon-cells","silicon-cells":"other"}"#,
        r#"{"cells":"cells"}"#,
        r#"{"Cells":"silicon-cells"}"#,
        r#"{"cells":null}"#,
        r#"{"cells":"../other"}"#,
    ] {
        assert!(namespaces::Prefixes::parse(invalid).is_err());
    }
}
/// Starts a new version with these prefixes: `ting-server migrate`, then `serve`.
async fn open(db: &db::Db, prefixes: &namespaces::Prefixes) -> anyhow::Result<store::Store> {
    migrate(db, prefixes).await?;
    let store = store::Store::new(prefixes);
    store.check_prefixes(db).await?;
    Ok(store)
}
async fn text(db: &db::Db, sql: &'static str) -> anyhow::Result<String> {
    Ok(sqlx::query_scalar(sql).fetch_one(db.pool()).await?)
}
async fn count(db: &db::Db, sql: &'static str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(sql).fetch_one(db.pool()).await?)
}
#[tokio::test]
async fn existing_namespace_ownership_cannot_be_stolen_or_removed() -> anyhow::Result<()> {
    let p = principal();
    let default = namespaces::Prefixes::default();
    let db = TestDatabase::new(&default).await;
    let original = open(&db, &default).await?;
    run!(db, original.register_type(
        &p,
        "cells",
        &json!({"type":"cells.databaseFailing","description":"Existing owner","schema":{"type":"object"}}),
        None,
    ))?;
    assert!(open(&db, &aliases()).await.is_err());
    assert!(
        store::Store::new(&aliases())
            .check_prefixes(&db)
            .await
            .is_err()
    );
    assert_eq!(
        text(
            &db,
            "SELECT app FROM types WHERE name='cells.databaseFailing'"
        )
        .await?,
        "cells"
    );
    assert_eq!(
        text(
            &db,
            "SELECT owner_app FROM type_namespaces WHERE prefix='cells'"
        )
        .await?,
        "cells"
    );
    let db = TestDatabase::new(&default).await;
    // Even an unused explicitly configured alias is durably reserved. A stale
    // process opened before the reservation cannot subsequently claim that prefix.
    let stale = open(&db, &default).await?;
    // A version with new prefixes does not serve before `migrate` has reserved them.
    let early = store::Store::new(&aliases()).check_prefixes(&db).await;
    assert!(
        early
            .unwrap_err()
            .to_string()
            .contains("ting-server migrate")
    );
    let owner = open(&db, &aliases()).await?;
    assert!(
        run!(db, stale.register_type(
            &p,
            "cells",
            &json!({"type":"cells.databaseFailing","description":"Takeover","schema":{"type":"object"}}),
            None
        ))
        .is_err()
    );
    run!(db, owner.register_type(
        &p,
        "silicon-cells",
        &json!({"type":"cells.databaseFailing","description":"Owned by actual app","schema":{"type":"object"}}),
        None,
    ))?;
    assert!(open(&db, &default).await.is_err());
    assert!(
        open(
            &db,
            &namespaces::Prefixes::parse(r#"{"cells":"unrelated"}"#)?
        )
        .await
        .is_err()
    );
    let reopened = open(&db, &aliases()).await?;
    assert_eq!(run!(db, reopened.types_for_app("silicon-cells"))?.len(), 1);
    assert!(run!(db, reopened.types_for_app("cells"))?.is_empty());
    Ok(())
}
#[tokio::test]
async fn historical_senders_and_preferences_keep_canonical_app_identity() -> anyhow::Result<()> {
    let default = namespaces::Prefixes::default();
    let db = TestDatabase::new(&default).await;
    let p = principal();
    let old = open(&db, &default).await?;
    run!(
        db,
        old.preference(
            &p,
            &json!({"app_id":"cells","type":"cells.databaseFuture","enabled":false}),
            false,
        )
    )?;
    let mapped = open(&db, &aliases()).await?;
    // A recipient may remove an old personal preference without gaining authority
    // to write a preference under a now-different type owner.
    assert!(
        run!(
            db,
            mapped.preference(
                &p,
                &json!({"app_id":"cells","type":"cells.databaseFuture","enabled":true}),
                false
            )
        )
        .is_err()
    );
    run!(
        db,
        mapped.preference(
            &p,
            &json!({"app_id":"cells","type":"cells.databaseFuture"}),
            true,
        )
    )?;
    assert!(run!(db, mapped.preferences(&p, &json!({})))?.is_empty());
    let db = TestDatabase::new(&default).await;
    sqlx::query("INSERT INTO tings(id,ctx,app,recipient,type,created,body,silent) VALUES('historic','accounts','cells',$1,'cells.database.legacy',$2,'{}',false)")
        .bind(ACCOUNT)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(db.pool())
        .await?;
    assert!(
        open(&db, &aliases()).await.is_err(),
        "historical sender ownership must not be transferred even if its type row is absent"
    );
    Ok(())
}
async fn fixture_proof(Json(body): Json<Value>) -> Json<Value> {
    let token = body["proof_token"].as_str().unwrap_or("");
    let (issuer, kind) = match token {
        "sap_cells" => ("silicon-cells", "app_verification"),
        "sap_cells_user" => ("silicon-cells", "user_verification"),
        "sap_wrong" => ("cells", "app_verification"),
        "sap_other" => ("other", "app_verification"),
        _ => return Json(json!({"valid":false})),
    };
    Json(
        json!({"valid":true,"receiving_app":{"app_id":"ting"},"issuing_app":{"app_id":issuer},"expires_at":expiration(),"kind":kind,"scopes":["types.manage","tings.send","tings.read","tings.read.update","subscriptions.register","subscriptions.read","subscriptions.revoke"],"user":account()}),
    )
}
async fn fixture_token() -> Json<Value> {
    Json(
        json!({"account":account(),"refresh_token":"sar_fixture","refresh_token_expires_at":expiration()}),
    )
}
async fn fixture_introspection() -> Json<Value> {
    Json(
        json!({"active":true,"sub":ACCOUNT,"aud":"ting","kind":"carbon","token_type":"refresh_token","exp":chrono::Utc::now().timestamp()+3600,"id":"c:fixture"}),
    )
}
async fn fixture_authors(Path(app): Path<String>) -> Json<Value> {
    // The same fixture person authors both apps. Rejection of /apps/cells/types
    // therefore demonstrates prefix ownership, not incidental missing authorship.
    Json(
        json!({"items":if matches!(app.as_str(),"silicon-cells"|"cells"){vec![json!({"uuid":ACCOUNT})]}else{vec![]}}),
    )
}
async fn spawn(router: Router) -> anyhow::Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    Ok((url, task))
}
async fn call(
    client: &reqwest::Client,
    url: &str,
    method: reqwest::Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> anyhow::Result<(u16, Value)> {
    let mut request = client
        .request(method, format!("{url}{path}"))
        .bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status().as_u16();
    Ok((status, response.json().await?))
}
async fn send(client: &reqwest::Client, url: &str, key: &str) -> anyhow::Result<Value> {
    let (status,result)=call(client,url,reqwest::Method::POST,"/v1/tings","sap_cells",Some(json!({"type":"cells.databaseFailing","for":ACCOUNT,"key":key,"data":{"message":"fixture"}}))).await?;
    assert_eq!(status, 202, "{result}");
    Ok(result)
}
#[tokio::test]
async fn real_http_alias_authority_registration_preferences_and_history() -> anyhow::Result<()> {
    http_acceptance(None).await
}
#[tokio::test]
#[ignore = "Run scripts/test-prefix-aliases.py to build and exercise the actual CLI"]
async fn real_cli_alias_registration_preferences_and_history() -> anyhow::Result<()> {
    let binary = std::env::var("TING_TEST_CLI")?;
    http_acceptance(Some(&binary)).await
}
async fn cli(
    binary: &str,
    home: &std::path::Path,
    (url, accounts): (&str, &str),
    args: &[&str],
    stdin: &str,
) -> anyhow::Result<Value> {
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new(binary)
        .env("SILICON_HOME", home)
        .args([
            "--ting-backend-url",
            url,
            "--accounts-backend-url",
            accounts,
            "--json",
        ])
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin.as_bytes()).await?;
    drop(input);
    let output = tokio::time::timeout(std::time::Duration::from_secs(15), child.wait_with_output())
        .await??;
    anyhow::ensure!(
        output.status.success(),
        "CLI fixture operation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}
async fn http_acceptance(binary: Option<&str>) -> anyhow::Result<()> {
    let fixture = Router::new()
        .route("/v1/proofs/verify", post(fixture_proof))
        .route("/v1/oauth/token", post(fixture_token))
        .route("/v1/oauth/introspect", post(fixture_introspection))
        .route("/v1/accounts/{account}", get(|| async { Json(account()) }))
        .route("/v1/apps/{app}/authors", get(fixture_authors));
    let (upstream, fixture_task) = spawn(fixture).await?;
    let accounts = upstream.clone();
    let db = TestDatabase::new(&aliases()).await;
    let config = Config {
        type_prefix_aliases: aliases(),
        encryption_key: "41".repeat(32),
        accounts_url: upstream.clone(),
        accounts_app_id: "ting".into(),
        accounts_app_secret: "fixture-only".into(),
        apps_url: upstream,
        frontend_origin: "http://localhost".into(),
        public_origin: "http://localhost".into(),
        browser_origins: vec![],
        repository_url: "https://example.com/repo".into(),
        docs_url: "https://example.com/docs".into(),
        rust_package: "silicon-ting-client".into(),
        drain: Duration::ZERO,
        remember_sign_ins: REMEMBER_SIGN_INS,
    };
    let app = App::new(config, (*db).clone()).await?;
    let (url, server) = spawn(router(app.clone())).await?;
    let client = reqwest::Client::new();
    let response = client
        .post(format!("{url}/v1/session"))
        .header("Idempotency-Key", "fixture-login-key-0001")
        .json(&json!({"slt":"slt_fixture"}))
        .send()
        .await?;
    let status = response.status().as_u16();
    let login: Value = response.json().await?;
    assert_eq!(status, 201, "{login}");
    let token = login["session_token"].as_str().unwrap();
    let definition = json!({"type":"cells.databaseFailing","description":"Database failure","schema":{"type":"object","properties":{"message":{"type":"string"}}}});
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/apps/silicon-cells/types",
        token,
        Some(definition.clone()),
    )
    .await?;
    assert_eq!(status, 201);
    let (status, replay) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/apps/silicon-cells/types",
        "sap_cells",
        Some(definition.clone()),
    )
    .await?;
    assert_eq!(status, 200, "{replay}");
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/apps/silicon-cells/types",
        "sap_wrong",
        Some(definition.clone()),
    )
    .await?;
    assert_eq!(status, 403);
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/apps/silicon-cells/types",
        token,
        Some(definition.clone()),
    )
    .await?;
    assert_eq!(status, 200);
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/apps/cells/types",
        token,
        Some(definition),
    )
    .await?;
    assert_eq!(status, 400);
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::PATCH,
        "/v1/apps/silicon-cells/types/cells.databaseFailing",
        token,
        Some(json!({"description":"Updated by real owner"})),
    )
    .await?;
    assert_eq!(status, 200);
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::PATCH,
        "/v1/apps/cells/types/cells.databaseFailing",
        token,
        Some(json!({"description":"Takeover"})),
    )
    .await?;
    assert_eq!(status, 404);
    let (status, listed) = call(
        &client,
        &url,
        reqwest::Method::GET,
        "/v1/apps/silicon-cells/types",
        token,
        None,
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(listed["items"][0]["type"], "cells.databaseFailing");
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/subscriptions",
        "sap_cells_user",
        Some(json!({"app_id":"cells"})),
    )
    .await?;
    assert_eq!(status, 403);
    let (status, subscription) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/subscriptions",
        "sap_cells_user",
        Some(json!({"app_id":"silicon-cells"})),
    )
    .await?;
    assert_eq!(status, 201);
    assert_eq!(subscription["app_id"], "silicon-cells");
    assert_eq!(send(&client, &url, "send-1").await?["silent"], false);
    for proof in ["sap_wrong", "sap_other"] {
        let (status, _) = call(
            &client,
            &url,
            reqwest::Method::POST,
            "/v1/tings",
            proof,
            Some(json!({"type":"cells.databaseFailing","for":ACCOUNT,"key":"wrong","data":{}})),
        )
        .await?;
        assert_eq!(status, 403);
    }
    for (preference, key, silent) in [
        (
            json!({"app_id":"silicon-cells","mode":"silent"}),
            "send-2",
            true,
        ),
        (
            json!({"app_id":"silicon-cells","mode":"allowed"}),
            "send-3",
            false,
        ),
        (
            json!({"app_id":"silicon-cells","type":"cells.databaseFailing","mode":"silent"}),
            "send-4",
            true,
        ),
    ] {
        let (status, _) = call(
            &client,
            &url,
            reqwest::Method::PUT,
            "/v1/preferences",
            token,
            Some(preference),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(send(&client, &url, key).await?["silent"], silent);
    }
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::PUT,
        "/v1/preferences",
        token,
        Some(json!({"app_id":"cells","type":"cells.databaseFailing","enabled":true})),
    )
    .await?;
    assert_eq!(status, 400);
    let (_, preferences) = call(
        &client,
        &url,
        reqwest::Method::GET,
        "/v1/preferences?app_id=silicon-cells&type=cells.databaseFailing",
        token,
        None,
    )
    .await?;
    assert_eq!(preferences["items"].as_array().unwrap().len(), 1);
    assert_eq!(preferences["items"][0]["app_id"], "silicon-cells");
    let (status, history) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/sent/query",
        "sap_cells",
        Some(json!({"app_id":"silicon-cells","type":"cells.databaseFailing"})),
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(history["items"].as_array().unwrap().len(), 4);
    let (status, foreign) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/sent/query",
        "sap_wrong",
        Some(json!({"app_id":"cells"})),
    )
    .await?;
    assert_eq!(status, 200);
    assert!(foreign["items"].as_array().unwrap().is_empty());
    let (status, _) = call(
        &client,
        &url,
        reqwest::Method::POST,
        "/v1/sent/query",
        "sap_cells",
        Some(json!({"app_id":"cells"})),
    )
    .await?;
    assert_eq!(status, 403);
    // Type rules use the canonical owner even when its notification label has an alias.
    // Silencing already queued work must defer it to a digest, not deliver it immediately.
    let p = principal();
    let store = &app.store;
    let rule =
        |mode: &str| json!({"app_id":"silicon-cells","type":"cells.databaseFailing","mode":mode});
    run!(
        db,
        store.preference(
            &p,
            &json!({"app_id":"silicon-cells","type":"cells.databaseFailing"}),
            true,
        )
    )?;
    run!(
        db,
        store.preference(
            &p,
            &json!({"app_id":"silicon-cells","mode":"allowed"}),
            false,
        )
    )?;
    run!(db, store.preference(&p, &rule("silent"), false))?;
    let muted = run!(
        db,
        store.create_hook(&p, "receiver-muted", "hook-muted", &json!({}))
    )?;
    assert_eq!(muted["pending"], 0);
    run!(db, store.preference(&p, &rule("allowed"), false))?;
    send(&client, &url, "hook-catchup").await?;
    let hook = run!(
        db,
        store.create_hook(&p, "receiver", "hook-enabled", &json!({}))
    )?;
    assert_eq!(hook["pending"], 1);
    let hid = hook["id"].as_str().unwrap();
    run!(db, store.preference(&p, &rule("silent"), false))?;
    assert!(run!(db, store.offer("receiver", hid))?.is_none());
    run!(db, store.preference(&p, &rule("allowed"), false))?;
    assert!(run!(db, store.offer("receiver", hid))?.is_none());
    send(&client, &url, "hook-future").await?;
    assert_eq!(
        run!(db, store.offer("receiver", hid))?.unwrap()["tings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        text(
            &db,
            "SELECT owner_app FROM type_namespaces WHERE ctx='accounts' AND prefix='cells'"
        )
        .await?,
        "silicon-cells"
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM tings WHERE app='silicon-cells' AND type='cells.databaseFailing'"
        )
        .await?,
        6
    );
    assert_eq!(
        count(&db, "SELECT count(*) FROM grants WHERE app='cells'").await?,
        0
    );
    if let Some(binary) = binary {
        let home = Directory::new();
        assert_eq!(
            cli(
                binary,
                &home.0,
                (&url, &accounts),
                &["login", "--token-stdin"],
                "slt_fixture_cli\n"
            )
            .await?["authenticated"],
            true
        );
        let registered = cli(
            binary,
            &home.0,
            (&url, &accounts),
            &[
                "types",
                "register",
                "--app",
                "silicon-cells",
                "--type",
                "cells.databaseCli",
                "--description",
                "CLI alias fixture",
                "--schema",
                "{\"type\":\"object\"}",
            ],
            "",
        )
        .await?;
        assert_eq!(registered["type"], "cells.databaseCli");
        assert_eq!(
            cli(
                binary,
                &home.0,
                (&url, &accounts),
                &[
                    "types",
                    "update",
                    "--app",
                    "silicon-cells",
                    "--type",
                    "cells.databaseCli",
                    "--description",
                    "Updated CLI alias fixture"
                ],
                ""
            )
            .await?["description"],
            "Updated CLI alias fixture"
        );
        assert_eq!(
            cli(
                binary,
                &home.0,
                (&url, &accounts),
                &[
                    "preferences",
                    "set",
                    "--app",
                    "silicon-cells",
                    "--type",
                    "cells.databaseCli",
                    "--mode",
                    "silent"
                ],
                ""
            )
            .await?["app_id"],
            "silicon-cells"
        );
        let request = home.0.join("query.json");
        let request = request.to_str().unwrap();
        cli(
            binary,
            &home.0,
            (&url, &accounts),
            &[
                "sent",
                "list",
                "--app",
                "silicon-cells",
                "--type",
                "cells.databaseFailing",
                "--write-request",
                request,
            ],
            "",
        )
        .await?;
        let history = cli(
            binary,
            &home.0,
            (&url, &accounts),
            &[
                "sent",
                "list",
                "--request-file",
                request,
                "--app-token-stdin",
            ],
            "sap_cells\n",
        )
        .await?;
        assert_eq!(history["items"].as_array().unwrap().len(), 6);
    }
    server.abort();
    fixture_task.abort();
    let _ = server.await;
    let _ = fixture_task.await;
    println!(
        "Verified real HTTP Accounts proof identity, alias type registration/update, canonical subscriptions/sent history, app/type preferences and cross-app denial on Postgres."
    );
    Ok(())
}
