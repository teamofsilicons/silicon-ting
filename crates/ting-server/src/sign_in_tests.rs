//! How often Ting asks Accounts about a sign-in, and how soon a sign-out reaches it.
use super::*;
use crate::tests::{ALICE, Server};
use crate::upstream_tests::Trouble;
use axum::body::Body;
use futures_util::stream;
use std::{
    convert::Infallible,
    sync::{
        Mutex,
        atomic::{AtomicU64, AtomicUsize},
    },
    time::Instant,
};
use ting_client::websocket::{Event, WebSocket};
use tokio::sync::mpsc;

/// The sign-ins at the Accounts of a test, and its feed of sign-outs.
#[derive(Default)]
pub struct SignIns {
    questions: AtomicUsize,
    ended: AtomicBool,
    /// Without it Accounts answers 404, as one that is too old for it.
    has_feed: AtomicBool,
    feed: Mutex<Option<mpsc::UnboundedSender<&'static str>>>,
    acknowledged: AtomicU64,
}
impl SignIns {
    pub fn routes(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/v1/oauth/introspect", axum::routing::post(introspect))
            .route("/v1/events/stream", get(events))
            .route("/v1/events/ack", axum::routing::post(acknowledge))
            .with_state(self.clone())
    }
    fn questions(&self) -> usize {
        self.questions.load(Ordering::SeqCst)
    }
    /// Alice signs out at Accounts, not at Ting.
    fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        if let Some(feed) = &*self.feed.lock().unwrap() {
            let event = "event: signed_out\ndata: {\"account_uuid\":\"00000000-0000-4000-8000-000000000001\"}\nid: 7\n\n";
            assert!(event.contains(ALICE));
            feed.send(event).unwrap();
        }
    }
}
async fn introspect(State(sign_ins): State<Arc<SignIns>>) -> Json<Value> {
    sign_ins.questions.fetch_add(1, Ordering::SeqCst);
    if sign_ins.ended.load(Ordering::SeqCst) {
        return Json(json!({"active": false}));
    }
    Json(
        json!({"active": true, "sub": ALICE, "aud": "ting", "kind": "carbon",
        "token_type": "refresh_token", "exp": store::now() + 3600, "id": "c:alice"}),
    )
}
async fn events(State(sign_ins): State<Arc<SignIns>>) -> Response {
    if !sign_ins.has_feed.load(Ordering::SeqCst) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (feed, waiting) = mpsc::unbounded_channel();
    // As Accounts greets a receiver that it does not know yet.
    feed.send("event: reset\ndata: {}\nid: 1\n\n").unwrap();
    feed.send("event: ready\ndata: {}\n\n").unwrap();
    *sign_ins.feed.lock().unwrap() = Some(feed);
    let frames = stream::unfold(waiting, |mut waiting| async {
        let frame = waiting.recv().await?;
        Some((Ok::<_, Infallible>(frame), waiting))
    });
    Body::from_stream(frames).into_response()
}
async fn acknowledge(State(sign_ins): State<Arc<SignIns>>, Json(ack): Json<Value>) -> Json<Value> {
    let id = ack["id"].as_u64().unwrap();
    sign_ins.acknowledged.store(id, Ordering::SeqCst);
    Json(json!({}))
}

async fn until(what: &str, seconds: u64, is_so: impl Fn() -> bool) {
    let wait = async {
        while !is_so() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(seconds), wait).await;
    waited.unwrap_or_else(|_| panic!("not within {seconds} s: {what}"));
}
/// Ting's answer to `GET /v1/me`: 200, or the status and the code of the error.
async fn me(server: &Server, token: &str) -> (u16, String) {
    let answer = reqwest::Client::new()
        .get(format!("{}/v1/me", server.client.origin))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    let status = answer.status().as_u16();
    let body: Value = answer.json().await.unwrap();
    let code = body["error"]["code"].as_str().unwrap_or("").to_owned();
    (status, code)
}
fn signed_out() -> (u16, String) {
    (401, "session_expired".into())
}
fn unavailable() -> (u16, String) {
    (503, "dependency_unavailable".into())
}

#[tokio::test]
async fn many_requests_with_one_sign_in_cost_one_question() {
    let server = Server::start().await;
    let token = server.login().await;
    let together = (0..50).map(|_| me(&server, &token));
    for (status, _) in futures_util::future::join_all(together).await {
        assert_eq!(status, 200);
    }
    for path in ["/v1/inbox", "/v1/preferences", "/v1/webhooks"] {
        let answer = server.client.json("GET", path, None, Some(&token)).await;
        assert!(answer.is_ok(), "{path}");
    }
    let mut socket = WebSocket::connect(&server.client).await.unwrap();
    socket.register(&[], Some(&token)).await.unwrap();
    assert_eq!(server.sign_ins.questions(), 1);

    // Signing out at Ting itself needs no answer from Accounts.
    let out = server
        .client
        .json("DELETE", "/v1/session", None, Some(&token));
    out.await.unwrap();
    assert_eq!(me(&server, &token).await, signed_out());
    assert_eq!(server.sign_ins.questions(), 1);
}

#[tokio::test]
async fn a_sign_out_takes_effect_at_once_and_reaches_open_connections() {
    // While the feed is up, only the sign-out itself makes Ting ask again.
    let server = Server::start_with(|config| config.remember_sign_ins = Duration::ZERO).await;
    server.sign_ins.has_feed.store(true, Ordering::SeqCst);
    let token = server.login().await;
    let mut socket = WebSocket::connect(&server.client).await.unwrap();
    socket.watch_inbox(&token).await.unwrap();
    // The first question opens the feed. Answers are kept once it is open.
    until("the feed is open", 5, || {
        server.sign_ins.acknowledged.load(Ordering::SeqCst) == 1
    })
    .await;
    // Ting reads the rest of the greeting.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(me(&server, &token).await.0, 200);
    let before = server.sign_ins.questions();
    for _ in 0..20 {
        assert_eq!(me(&server, &token).await.0, 200);
    }
    assert_eq!(server.sign_ins.questions(), before);

    server.sign_ins.end();
    until("Ting heard of it", 5, || {
        server.sign_ins.acknowledged.load(Ordering::SeqCst) == 7
    })
    .await;
    assert_eq!(me(&server, &token).await, signed_out());
    // The connection is checked every 30 seconds.
    let left = tokio::time::timeout(Duration::from_secs(35), async {
        loop {
            if let Event::Paused { reason, .. } = socket.next_event().await.unwrap() {
                return reason;
            }
        }
    });
    assert_eq!(left.await.unwrap(), "session_expired");
}

#[tokio::test]
async fn without_the_feed_a_sign_out_takes_effect_within_the_limit() {
    let limit = Duration::from_secs(3);
    let server = Server::start_with(|config| config.remember_sign_ins = limit).await;
    let token = server.login().await;
    let asked = Instant::now();
    assert_eq!(me(&server, &token).await.0, 200);
    server.sign_ins.end();
    assert_eq!(me(&server, &token).await.0, 200, "it is remembered");
    while me(&server, &token).await.0 == 200 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(asked.elapsed() >= limit && asked.elapsed() < limit * 2);
    assert_eq!(me(&server, &token).await, signed_out());
    assert_eq!(server.sign_ins.questions(), 2);
}

#[tokio::test]
async fn while_accounts_is_down_only_remembered_sign_ins_work() {
    let limit = Duration::from_secs(3);
    let server = Server::start_with(|config| config.remember_sign_ins = limit).await;
    let token = server.login().await;
    let down = [Trouble::Answers(StatusCode::SERVICE_UNAVAILABLE); 500];
    server.script.plan("/v1/oauth/introspect", &down);
    assert_eq!(me(&server, &token).await, unavailable());
    server.script.plan("/v1/oauth/introspect", &[]);
    assert_eq!(me(&server, &token).await.0, 200);
    server.script.plan("/v1/oauth/introspect", &down);
    assert_eq!(me(&server, &token).await.0, 200);
    assert!(server.script.asked().is_empty());
    tokio::time::sleep(limit).await;
    assert_eq!(me(&server, &token).await, unavailable());
    server.script.plan("/v1/oauth/introspect", &[]);
    assert_eq!(me(&server, &token).await.0, 200, "nobody was signed out");
}

#[tokio::test]
async fn questions_about_sign_ins_offer_post_quantum_key_exchange_first() {
    use rustls::{NamedGroup, server::Acceptor};
    use tokio::io::AsyncReadExt;
    let accounts = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Server::start().await;
    let token = server.login().await;
    // Where the sign-in came from decides whether it is asked about, so the copy is moved with it.
    let mut config = server.app.config.clone();
    config.accounts_url = format!("https://{}", accounts.local_addr().unwrap());
    sqlx::query("UPDATE account_sessions SET accounts=$1")
        .bind(&config.accounts_url)
        .execute(server.app.db.pool())
        .await
        .unwrap();
    let moved = auth::Auth::new(&config, server.app.db.clone()).unwrap();
    let headers = HeaderMap::new();
    let greeting = async {
        let (mut socket, _) = accounts.accept().await.unwrap();
        let mut acceptor = Acceptor::default();
        loop {
            let mut bytes = [0; 4096];
            let read = socket.read(&mut bytes).await.unwrap();
            assert!(read > 0, "the connection ended before its greeting");
            acceptor.read_tls(&mut &bytes[..read]).unwrap();
            if let Some(accepted) = acceptor.accept().map_err(|(error, _)| error).unwrap() {
                return accepted.client_hello().named_groups().unwrap().to_vec();
            }
        }
    };
    let (groups, answer) = tokio::join!(greeting, moved.authenticate(&token, &headers));
    assert_eq!(groups[0], NamedGroup::X25519MLKEM768);
    assert_eq!(answer.err().unwrap().status, 503);
}
