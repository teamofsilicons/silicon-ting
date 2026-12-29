use super::*;
use crate::{
    sign_in_tests::SignIns,
    testing::TestDatabase,
    upstream_tests::{Script, play},
};
use std::sync::atomic::AtomicUsize;
use ting_client::{
    Client,
    websocket::{Event, WebSocket},
};

pub const ALICE: &str = "00000000-0000-4000-8000-000000000001";
pub const BOB: &str = "00000000-0000-4000-8000-000000000002";
/// No account has this one, nor the handle c:nobody.
const NOBODY: &str = "00000000-0000-4000-8000-000000000003";

fn account(id: &str) -> Value {
    if id == BOB || id == "c:bob" {
        json!({"uuid": BOB, "id": "c:bob", "kind": "carbon", "status": "active"})
    } else {
        json!({"uuid": ALICE, "id": "c:alice", "kind": "carbon", "status": "active"})
    }
}

/// One running copy.
pub struct Node {
    pub app: Shared,
    pub client: Client,
    /// Stops all timers of this copy when it is dropped.
    pub timers: tokio::task::JoinSet<()>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Node {
    fn drop(&mut self) {
        self.server.abort();
    }
}
/// A copy, with an Accounts and a database that further copies can share.
pub struct Server {
    node: Node,
    accounts: tokio::task::JoinHandle<()>,
    /// How often Accounts was asked to exchange a login token.
    pub logins: Arc<AtomicUsize>,
    /// How often Accounts was asked who an account is.
    pub lookups: Arc<AtomicUsize>,
    /// Lets Accounts break a connection or refuse.
    pub script: Arc<Script>,
    pub sign_ins: Arc<SignIns>,
    pub database: TestDatabase,
}
impl std::ops::Deref for Server {
    type Target = Node;
    fn deref(&self) -> &Node {
        &self.node
    }
}
impl std::ops::DerefMut for Server {
    fn deref_mut(&mut self) -> &mut Node {
        &mut self.node
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.accounts.abort();
    }
}

impl Server {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }
    pub async fn start_with(change: impl FnOnce(&mut Config)) -> Self {
        let accounts = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let accounts_url = format!("http://{}", accounts.local_addr().unwrap());
        let logins = Arc::new(AtomicUsize::new(0));
        let counted = logins.clone();
        let lookups = Arc::new(AtomicUsize::new(0));
        let looked = lookups.clone();
        let lookup = get(move |Path(id): Path<String>| {
            looked.fetch_add(1, Ordering::SeqCst);
            async move {
                if id == NOBODY || id == "c:nobody" {
                    response(404, json!({"error": "account_not_found"}))
                } else {
                    response(200, account(&id))
                }
            }
        });
        let script = Arc::new(Script::default());
        let sign_ins = Arc::new(SignIns::default());
        let accounts_router = Router::new().route("/.well-known/openid-configuration", get(|| async {
            Json(json!({"issuer": "https://accounts.company.test",
                "authorization_endpoint": "https://accounts.company.test/authorize?tenant=one"}))
        }))
        .route(
            "/v1/proofs/verify",
            axum::routing::post(|Json(body): Json<Value>| async move {
                if body["proof_token"] == "sap_slow" {
                    tokio::time::sleep(Duration::from_secs(11)).await;
                }
                if body["proof_token"] == "sap_refused" {
                    return Json(json!({"valid": false}));
                }
                Json(json!({
                    "valid": true, "kind": if body["proof_token"] == "sap_user" { "user_verification" } else { "app_verification" },
                    "issuing_app": {"app_id": "demo"}, "receiving_app": {"app_id": "ting"},
                    "scopes": ["tings.send", "subscriptions.register"], "user": account(ALICE),
                    "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
                }))
            }),
        )
        .route("/v1/oauth/token", axum::routing::post(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            async {
                Json(json!({"account": account(ALICE), "refresh_token": "sar_test",
                    "refresh_token_expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()}))
            }
        }))
        .merge(sign_ins.routes())
        .route("/v1/accounts/{id}", lookup.clone())
        .route("/v1/accounts/by-id/{id}", lookup)
        // Also stands in for Silicon Apps, when a test sets its address to this one.
        .route("/v1/apps", get(|| async { Json(json!({"items": [], "total": 0})) }))
        .layer(middleware::from_fn_with_state(script.clone(), play));
        let accounts_task =
            tokio::spawn(async move { axum::serve(accounts, accounts_router).await.unwrap() });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut config = Config {
            type_prefix_aliases: namespaces::Prefixes::default(),
            encryption_key: "00".repeat(32),
            accounts_url,
            accounts_app_id: "ting".into(),
            accounts_app_secret: "test-only".into(),
            apps_url: origin.clone(),
            frontend_origin: origin.clone(),
            public_origin: origin.clone(),
            browser_origins: vec![],
            repository_url: "https://example.com/ting".into(),
            docs_url: "https://example.com/docs".into(),
            rust_package: "silicon-ting-client".into(),
            drain: Duration::ZERO,
            remember_sign_ins: REMEMBER_SIGN_INS,
        };
        change(&mut config);
        let database = TestDatabase::new(&config.type_prefix_aliases).await;
        let app = App::new(config, (*database).clone()).await.unwrap();
        run!(app.db, app.store.register_type(&auth::Principal {
            context: "accounts".into(), id: uuid::Uuid::new_v4().to_string(),
            kind: "silicon".into(), session: "test-author".into(),
        }, "demo", &json!({
            "type": "demo.finished", "description": "A task finished",
            "schema": {"type": "object", "properties": {"task": {"type": "string"}}, "required": ["task"], "additionalProperties": false}
        }), None)).unwrap();
        Self {
            node: Node::start(app, listener),
            accounts: accounts_task,
            logins,
            lookups,
            script,
            sign_ins,
            database,
        }
    }
    /// Another copy with a pool of its own.
    pub async fn another_copy(&self) -> Node {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let db = db::Db::new(&self.database.url, 5).unwrap();
        let app = App::new(self.app.config.clone(), db).await.unwrap();
        Node::start(app, listener)
    }
}
impl Node {
    fn start(app: Shared, listener: tokio::net::TcpListener) -> Self {
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let service = router(app.clone());
        Self {
            timers: copies::start(&app),
            app,
            client: Client::new(&origin).unwrap(),
            server: tokio::spawn(async move { axum::serve(listener, service).await.unwrap() }),
        }
    }

    pub async fn send(
        &self,
        session_id: &str,
        key: &str,
        data: Value,
    ) -> ting_client::Result<Value> {
        self.client
            .json(
                "POST",
                "/v1/tings",
                Some(json!({
                    "type": "demo.finished", "session_id": session_id, "key": key, "data": data
                })),
                Some("sap_test_only"),
            )
            .await
    }

    pub async fn login(&self) -> String {
        let result = self
            .client
            .request(
                "POST",
                "/v1/session",
                Some(br#"{"slt":"slt_test"}"#.to_vec()),
                None,
                Some("test-login-operation"),
            )
            .await
            .unwrap();
        result["session_token"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn anonymous_sessions_receive_only_registered_apps_and_disappear_on_disconnect() {
    let server = Server::start().await;
    let mut socket = WebSocket::connect(&server.client).await.unwrap();
    let sid = socket.session_id().to_owned();
    let error = server
        .send(&sid, "unregistered", json!({"task": "first"}))
        .await
        .unwrap_err();
    assert_eq!(error.code, "recipient_not_registered");
    socket.register(&["demo".into()], None).await.unwrap();
    let accepted = server
        .send(&sid, "registered", json!({"task": "second"}))
        .await
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(3), socket.next_event())
        .await
        .unwrap()
        .unwrap();
    match event {
        Event::Tings {
            webhook_id,
            session_id,
            tings,
        } => {
            assert!(webhook_id.is_none());
            assert_eq!(session_id.as_deref(), Some(sid.as_str()));
            assert_eq!(tings.len(), 1);
            assert_eq!(tings[0]["id"], accepted["id"]);
            assert_eq!(tings[0]["data"]["task"], "second");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    let replay = server
        .send(&sid, "registered", json!({"task": "second"}))
        .await
        .unwrap();
    assert_eq!(replay["id"], accepted["id"]);
    drop(socket);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if server
                .send(
                    &sid,
                    &uuid::Uuid::new_v4().to_string(),
                    json!({"task": "third"}),
                )
                .await
                .is_err()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn public_schemas_are_enforced_before_acceptance() {
    let server = Server::start().await;
    let public = reqwest::Client::new()
        .get(format!("{}/v1/apps/demo/types", server.client.origin))
        .header("Origin", "https://another-app.example")
        .send()
        .await
        .unwrap();
    assert!(public.status().is_success());
    assert_eq!(public.headers()["access-control-allow-origin"], "*");
    assert!(
        !public
            .headers()
            .contains_key("access-control-allow-credentials")
    );
    let private = reqwest::Client::new()
        .get(format!("{}/v1/preferences", server.client.origin))
        .header("Origin", "https://another-app.example")
        .send()
        .await
        .unwrap();
    assert_eq!(private.status(), StatusCode::FORBIDDEN);
    let catalog = server
        .client
        .json("GET", "/v1/apps/demo/types", None, None)
        .await
        .unwrap();
    assert_eq!(catalog["items"][0]["type"], "demo.finished");
    assert_eq!(catalog["items"][0]["schema"]["required"], json!(["task"]));
    let mut socket = WebSocket::connect(&server.client).await.unwrap();
    socket.register(&["demo".into()], None).await.unwrap();
    assert!(
        server
            .send(socket.session_id(), "invalid", json!({"task": 42}))
            .await
            .is_err()
    );
    assert!(
        server
            .send(socket.session_id(), "valid", json!({"task": "ready"}))
            .await
            .is_ok()
    );
    // Type ownership is checked against the verified app even for anonymous targets.
    let rejected = server.client.json("POST", "/v1/tings", Some(json!({
        "type": "someoneelse.finished", "session_id": socket.session_id(), "key": "wrong-app", "data": {}
    })), Some("sap_test_only")).await;
    assert!(rejected.is_err());
    assert!(
        run!(server.app.db, server.app.store.types_for_app("demo"))
            .unwrap()
            .len()
            == 1
    );
}

#[tokio::test]
async fn heartbeat_continues_while_accounts_verification_is_slow() {
    let server = Server::start().await;
    let mut socket = WebSocket::connect(&server.client).await.unwrap();
    socket.register(&["demo".into()], None).await.unwrap();
    let prepared = ting_client::Prepared::new(ting_client::ProofOperation::Send, serde_json::to_vec(&json!({
        "type": "demo.finished", "session_id": socket.session_id(), "key": "slow-proof", "data": {"task": "done"}
    })).unwrap()).unwrap();
    let accepted = socket.send(&prepared, "sap_slow").await.unwrap();
    assert_eq!(accepted["status"], "accepted");
    assert!(socket.is_connected());
}

/// The status and the body of an answer to this request.
async fn ask(server: &Server, path: &str, body: &Value, proof: Option<&str>) -> (u16, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("{}{path}", server.client.origin))
        .json(body);
    if let Some(proof) = proof {
        request = request.bearer_auth(proof);
    }
    let answer = request.send().await.unwrap();
    (answer.status().as_u16(), answer.json().await.unwrap())
}

#[tokio::test]
async fn without_a_valid_proof_no_account_is_looked_up_and_none_is_revealed() {
    let server = Server::start().await;
    let named = |path: &str, name: &str| match path {
        "/v1/tings" | "/v1/tings/batch" => {
            let ting = json!({"type": "demo.finished", "for": name, "from": name, "key": "k", "data": {"task": "t"}});
            if path == "/v1/tings" {
                ting
            } else {
                json!({"tings": [ting]})
            }
        }
        _ => json!({"app_id": "demo", "for": name}),
    };
    for path in [
        "/v1/tings",
        "/v1/tings/batch",
        "/v1/subscriptions",
        "/v1/subscriptions/query",
        "/v1/subscriptions/revoke",
        "/v1/sent/query",
        "/v1/sent/read",
    ] {
        // A proof that is good, but of the other kind.
        let other_kind = if path == "/v1/subscriptions" {
            "sap_test_only"
        } else {
            "sap_user"
        };
        for proof in [
            None,
            Some("nonsense"),
            Some("ting_session"),
            Some("sap_refused"),
            Some(other_kind),
        ] {
            let known = ask(&server, path, &named(path, "c:bob"), proof).await;
            assert_eq!(known.0, 403, "{path} {proof:?}");
            for name in [BOB, "c:nobody", NOBODY] {
                let answer = ask(&server, path, &named(path, name), proof).await;
                assert_eq!(answer, known, "{path} {proof:?} {name}");
            }
        }
    }
    // Good proofs that do not name the action, or belong to another app than the body says.
    for (path, body) in [
        ("/v1/sent/query", json!({"app_id": "demo"})),
        ("/v1/tings", json!({"type": "other.finished"})),
        ("/v1/tings", json!({"app_id": "other"})),
    ] {
        let mut answers = vec![];
        for name in ["c:bob", "c:nobody"] {
            let mut body = body.clone();
            body["for"] = name.into();
            answers.push(ask(&server, path, &body, Some("sap_test_only")).await);
        }
        assert_eq!(answers[0].0, 403, "{path} {body}");
        assert_eq!(answers[0], answers[1], "{path} {body}");
    }
    // The same on a live connection, which needs no sign-in.
    let mut socket = WebSocket::connect(&server.client).await.unwrap();
    for name in ["c:bob", "c:nobody"] {
        let body = serde_json::to_vec(&named("/v1/tings", name)).unwrap();
        let send = ting_client::Prepared::new(ting_client::ProofOperation::Send, body).unwrap();
        let refused = socket.send(&send, "sap_refused").await.unwrap_err();
        assert_eq!(refused.code, "permission_denied");
    }
    assert_eq!(server.lookups.load(Ordering::SeqCst), 0);

    // With a good proof the answers say what is wrong with the account.
    for (name, status, code) in [
        ("c:bob", 403, "recipient_not_registered"),
        ("c:nobody", 404, "not_found"),
    ] {
        let body = named("/v1/tings", name);
        let (got, answer) = ask(&server, "/v1/tings", &body, Some("sap_test_only")).await;
        assert_eq!((got, &answer["error"]["code"]), (status, &json!(code)));
    }
    assert_eq!(server.lookups.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn one_request_asks_about_the_same_person_once() {
    let server = Server::start().await;
    let token = server.login().await;
    let subscribe = |name: &str| json!({"app_id": "demo", "for": name});
    let ting = |to: &str, from: &str| json!({"type": "demo.finished", "for": to, "from": from, "key": uuid::Uuid::new_v4(), "data": {"task": "t"}});
    for (path, body, proof, status, lookups) in [
        // The proof names its person.
        (
            "/v1/subscriptions",
            subscribe("c:alice"),
            "sap_user",
            201,
            0,
        ),
        ("/v1/subscriptions", subscribe(ALICE), "sap_user", 200, 0),
        ("/v1/subscriptions", subscribe("c:bob"), "sap_user", 403, 1),
        (
            "/v1/subscriptions",
            subscribe("c:nobody"),
            "sap_user",
            404,
            1,
        ),
        (
            "/v1/tings",
            ting("c:alice", "c:alice"),
            "sap_test_only",
            202,
            1,
        ),
        ("/v1/tings", ting("c:alice", ALICE), "sap_test_only", 202, 1),
        (
            "/v1/tings",
            ting("c:alice", "c:bob"),
            "sap_test_only",
            202,
            2,
        ),
        (
            "/v1/tings",
            ting("c:alice", "c:nobody"),
            "sap_test_only",
            404,
            2,
        ),
    ] {
        server.lookups.store(0, Ordering::SeqCst);
        let answer = ask(&server, path, &body, Some(proof)).await;
        assert_eq!(answer.0, status, "{path} {body} {answer:?}");
        assert_eq!(
            server.lookups.load(Ordering::SeqCst),
            lookups,
            "{path} {body}"
        );
    }
    // The sign-in names its person too.
    for (name, status, lookups) in [
        ("c:alice", 200, 0),
        (ALICE, 200, 0),
        ("c:bob", 404, 1),
        ("c:nobody", 404, 1),
        ("alice", 400, 0),
    ] {
        server.lookups.store(0, Ordering::SeqCst);
        let answer = reqwest::Client::new()
            .get(format!(
                "{}/v1/subscriptions?for={name}",
                server.client.origin
            ))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status().as_u16(), status, "{name}");
        assert_eq!(server.lookups.load(Ordering::SeqCst), lookups, "{name}");
    }
}

#[tokio::test]
async fn identity_sessions_fan_out_target_and_honor_sender_blocks() {
    let server = Server::start().await;
    let token = server.login().await;
    server
        .client
        .json(
            "POST",
            "/v1/subscriptions",
            Some(json!({"app_id": "demo"})),
            Some("sap_user"),
        )
        .await
        .unwrap();
    let mut first = WebSocket::connect(&server.client).await.unwrap();
    let mut second = WebSocket::connect(&server.client).await.unwrap();
    let unrelated = WebSocket::connect(&server.client).await.unwrap();
    first.register(&[], Some(&token)).await.unwrap();
    second.register(&[], Some(&token)).await.unwrap();
    let sessions = server
        .client
        .json("GET", "/v1/sessions", None, Some(&token))
        .await
        .unwrap();
    assert_eq!(sessions["items"].as_array().unwrap().len(), 2);
    let all = server.client.json("POST", "/v1/tings", Some(json!({
        "type": "demo.finished", "for": "c:alice", "key": "all", "data": {"task": "everywhere"}
    })), Some("sap_test_only")).await.unwrap();
    for socket in [&mut first, &mut second] {
        let event = tokio::time::timeout(Duration::from_secs(3), socket.next_event())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, Event::Tings { tings, .. } if tings[0]["id"] == all["id"]));
    }
    let targeted = server
        .send(first.session_id(), "one", json!({"task": "here"}))
        .await
        .unwrap();
    assert_eq!(targeted["for"], ALICE);
    let event = tokio::time::timeout(Duration::from_secs(3), first.next_event())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(event, Event::Tings { tings, .. } if tings[0]["id"] == targeted["id"]));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), second.next_event())
            .await
            .is_err()
    );
    let wrong_session = server.client.json("POST", "/v1/tings", Some(json!({
        "type": "demo.finished", "for": "c:alice", "session_id": unrelated.session_id(), "key": "wrong-session", "data": {"task": "no"}
    })), Some("sap_test_only")).await.unwrap_err();
    assert_eq!(wrong_session.code, "session_gone");

    server
        .client
        .json(
            "PUT",
            "/v1/preferences",
            Some(json!({"from": "c:bob", "mode": "blocked"})),
            Some(&token),
        )
        .await
        .unwrap();
    let blocked = server.client.json("POST", "/v1/tings", Some(json!({
        "type": "demo.finished", "for": "c:alice", "from": "c:bob", "key": "blocked", "data": {"task": "no"}
    })), Some("sap_test_only")).await.unwrap();
    assert_eq!(blocked["status"], "blocked");
    let inbox = server
        .client
        .json("GET", "/v1/inbox", None, Some(&token))
        .await
        .unwrap();
    assert_eq!(inbox["items"].as_array().unwrap().len(), 2);
    let schedule = server
        .client
        .json(
            "PUT",
            "/v1/silent-schedule",
            Some(json!({"enabled":false,"time":"18:30","timezone":"Asia/Kolkata"})),
            Some(&token),
        )
        .await
        .unwrap();
    assert_eq!(schedule["enabled"], false);
    assert_eq!(schedule["time"], "18:30");
}

#[tokio::test]
async fn timezone_detection_initializes_midnight_without_overwriting_saved_choices() {
    let server = Server::start().await;
    let http = reqwest::Client::new();
    let login: Value = http
        .post(format!("{}/v1/session", server.client.origin))
        .header("Idempotency-Key", "timezone-login-operation")
        .json(&json!({"slt":"slt_timezone"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = login["session_token"].as_str().unwrap();
    let path = format!("{}/v1/silent-schedule", server.client.origin);
    let fallback: Value = http
        .get(&path)
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fallback["time"], "09:00");
    assert_eq!(fallback["timezone"], "UTC");
    let detected: Value = http
        .get(&path)
        .bearer_auth(token)
        .header("X-Ting-Timezone", "Asia/Kolkata")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detected["time"], "00:00");
    assert_eq!(detected["timezone"], "Asia/Kolkata");
    http.put(&path)
        .bearer_auth(token)
        .json(&json!({"time":"18:30","enabled":false}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let saved: Value = http
        .get(&path)
        .bearer_auth(token)
        .header("X-Ting-Timezone", "America/New_York")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["time"], "18:30");
    assert_eq!(saved["timezone"], "Asia/Kolkata");
    assert_eq!(saved["enabled"], false);
}

const PAGES: &str = "https://ting.company.test";

#[tokio::test]
async fn browser_sign_in_uses_the_published_page_and_returns_to_the_site() {
    let server = Server::start_with(|config| config.frontend_origin = PAGES.into()).await;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let nonce = "a".repeat(64);
    for (query, expected) in [
        (
            format!("popup_nonce={nonce}"),
            format!("{PAGES}/?accounts_popup=complete&nonce={nonce}&result=ok"),
        ),
        ("next=/preferences".into(), format!("{PAGES}/preferences")),
    ] {
        let login = http
            .get(format!("{}/v1/session/login?{query}", server.client.origin))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::FOUND);
        let page = url::Url::parse(login.headers()["location"].to_str().unwrap()).unwrap();
        let sent: std::collections::HashMap<_, _> = page.query_pairs().into_owned().collect();
        assert_eq!(page.host_str(), Some("accounts.company.test"));
        assert_eq!(
            (page.path(), sent["tenant"].as_str()),
            ("/authorize", "one")
        );
        assert_eq!(
            sent["redirect_uri"],
            format!("{}/v1/session/callback", server.client.origin)
        );
        let state = &sent["state"];
        let browser = login.headers()["set-cookie"].to_str().unwrap();
        let callback = http
            .get(format!(
                "{}/v1/session/callback?code=code-{state}&state={state}",
                server.client.origin
            ))
            .header("Cookie", browser.split(';').next().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(callback.status(), StatusCode::SEE_OTHER);
        assert_eq!(callback.headers()["location"], expected.as_str());
        let session = callback
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|cookie| cookie.to_str().ok())
            .find(|cookie| cookie.starts_with("ting_session="))
            .unwrap();
        assert!(session.contains("HttpOnly") && session.contains("SameSite=Lax"));
        assert!(!session.to_lowercase().contains("domain="));
        // The site calls from its own address with that cookie; no other site may.
        let cookie = session.split(';').next().unwrap();
        for (origin, status) in [
            (PAGES, StatusCode::OK),
            ("https://ting.company.test.example", StatusCode::FORBIDDEN),
        ] {
            let me = http
                .get(format!("{}/v1/me", server.client.origin))
                .header("Cookie", cookie)
                .header("Origin", origin)
                .send()
                .await
                .unwrap();
            assert_eq!(me.status(), status);
            assert_eq!(
                me.headers()
                    .get("access-control-allow-origin")
                    .map(|value| value.to_str().unwrap()),
                (origin == PAGES).then_some(PAGES)
            );
        }
    }
}

#[tokio::test]
async fn sign_ins_stay_with_the_accounts_that_issued_them() {
    let server = Server::start().await;
    let token = server.login().await;
    let headers = HeaderMap::new();
    assert!(server.app.auth.authenticate(&token, &headers).await.is_ok());

    // The same storage, now pointed at another Accounts that would accept any token.
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = server.app.config.clone();
    config.accounts_url = format!("http://{}", other.local_addr().unwrap());
    let answers = Router::new().fallback(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        async {
            Json(
                json!({"active": true, "sub": ALICE, "aud": "ting", "kind": "carbon",
                "token_type": "refresh_token", "exp": store::now() + 3600, "id": "c:alice"}),
            )
        }
    });
    let task = tokio::spawn(async move { axum::serve(other, answers).await.unwrap() });
    let moved = auth::Auth::new(&config, server.app.db.clone()).unwrap();
    let refused = moved.authenticate(&token, &headers).await.err().unwrap();
    assert_eq!(refused.body["error"]["code"], "session_expired");
    // Signing out there still works, and its Accounts is told once it is configured again.
    let id = auth::Auth::session_id(&token).unwrap();
    moved.sign_out(&id).await.unwrap();
    moved.revoke(&id).await.unwrap();
    moved.retry_revocations().await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    task.abort();
    assert!(
        server
            .app
            .auth
            .authenticate(&token, &headers)
            .await
            .is_err()
    );
}

#[test]
fn one_flag_moves_the_server_to_another_accounts() {
    command().debug_assert();
    let flags = command()
        .try_get_matches_from([
            "ting-server",
            "--accounts-backend-url",
            "https://backend.accounts.company.test",
        ])
        .unwrap();
    let mut saved = Saved::default();
    let choose = |flags: &clap::ArgMatches, saved: &Saved| {
        let flag = flags.get_one::<String>(ACCOUNTS_BACKEND.name);
        ACCOUNTS_BACKEND
            .resolve(flag.map(String::as_str), saved)
            .unwrap()
    };
    assert_eq!(
        choose(&flags, &saved).url,
        "https://backend.accounts.company.test"
    );
    let plain = command().try_get_matches_from(["ting-server"]).unwrap();
    assert_eq!(choose(&plain, &saved).url, ACCOUNTS_BACKEND.default);
    saved
        .set(&ACCOUNTS_BACKEND, "https://saved.company.test")
        .unwrap();
    assert_eq!(choose(&plain, &saved).source, "saved");
}
