//! What Ting does when Accounts or Apps end a connection or refuse.
use super::*;
use crate::tests::Server;
use axum::extract::Request;
use std::{collections::VecDeque, sync::Mutex};
use ting_client::websocket::WebSocket;

/// What the Accounts of a test does instead of answering.
#[derive(Clone, Copy)]
pub enum Trouble {
    Breaks,
    /// Says nothing for this long, and then breaks.
    BreaksAfter(Duration),
    /// Does its work, and breaks before the answer.
    LosesAnswer,
    Answers(StatusCode),
}
#[derive(Default)]
struct Plan {
    path: &'static str,
    troubles: VecDeque<Trouble>,
    /// The Idempotency-Key of each request to `path`.
    asked: Vec<Option<String>>,
}
#[derive(Default)]
pub struct Script(Mutex<Plan>);
impl Script {
    /// The next requests to `path` meet these troubles, one each. The ones after that are fine.
    pub fn plan(&self, path: &'static str, troubles: &[Trouble]) {
        *self.0.lock().unwrap() = Plan {
            path,
            troubles: troubles.iter().copied().collect(),
            asked: vec![],
        };
    }
    pub fn asked(&self) -> Vec<Option<String>> {
        self.0.lock().unwrap().asked.clone()
    }
}
pub async fn play(State(script): State<Arc<Script>>, request: Request, next: Next) -> Response {
    let trouble = {
        let mut plan = script.0.lock().unwrap();
        if request.uri().path() == plan.path {
            let key = request.headers().get("idempotency-key");
            plan.asked
                .push(key.map(|key| key.to_str().unwrap().to_owned()));
            plan.troubles.pop_front()
        } else {
            None
        }
    };
    match trouble {
        // Ends the task of this connection, and the connection with it.
        Some(Trouble::Breaks) => std::panic::resume_unwind(Box::new("the connection breaks")),
        Some(Trouble::BreaksAfter(time)) => {
            tokio::time::sleep(time).await;
            std::panic::resume_unwind(Box::new("the connection breaks"))
        }
        Some(Trouble::LosesAnswer) => {
            next.run(request).await;
            std::panic::resume_unwind(Box::new("the connection breaks"))
        }
        Some(Trouble::Answers(status)) => {
            (status, Json(json!({"error": "server_error"}))).into_response()
        }
        None => next.run(request).await,
    }
}
use Trouble::{Answers, Breaks, BreaksAfter};

#[tokio::test]
async fn a_broken_connection_costs_the_caller_nothing() {
    let server = Server::start_with(|config| {
        config.apps_url = config.accounts_url.clone();
        // Each request asks.
        config.remember_sign_ins = Duration::ZERO;
    })
    .await;
    let token = server.login().await;
    let http = reqwest::Client::new();
    // What goes wrong, Ting's answer, and how often it asked.
    const BUSY: Trouble = Answers(StatusCode::SERVICE_UNAVAILABLE);
    const RESTARTS: Trouble = Answers(StatusCode::BAD_GATEWAY);
    type Case = (&'static [Trouble], u16, usize);
    let always: [Case; 4] = [
        (&[], 200, 1),
        (&[Breaks], 200, 2),
        (&[Breaks, Breaks], 503, 2),
        (&[Breaks, RESTARTS], 503, 2),
    ];
    // Only the question about a sign-in is repeated after such an answer.
    let sign_in: [Case; 3] = [
        (&[BUSY], 200, 2),
        (&[RESTARTS], 200, 2),
        (&[BUSY, BUSY], 503, 2),
    ];
    let others: [Case; 2] = [(&[BUSY], 503, 1), (&[RESTARTS], 503, 1)];
    for (path, upstream, more) in [
        ("/v1/me", "/v1/oauth/introspect", &sign_in[..]),
        ("/v1/apps", "/v1/apps", &others[..]),
    ] {
        for &(troubles, status, questions) in always.iter().chain(more) {
            server.script.plan(upstream, troubles);
            let answer = http
                .get(format!("{}{path}", server.client.origin))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status().as_u16(), status, "{path}");
            assert_eq!(server.script.asked().len(), questions, "{path}");
        }
    }
}

#[tokio::test]
async fn a_repeated_question_about_a_sign_in_ends_in_time() {
    let server = Server::start().await;
    let token = server.login().await;
    let silence = [5, 60].map(|seconds| BreaksAfter(Duration::from_secs(seconds)));
    server.script.plan("/v1/oauth/introspect", &silence);
    let asked = std::time::Instant::now();
    let answer = server.client.json("GET", "/v1/me", None, Some(&token));
    assert_eq!(answer.await.unwrap_err().code, "dependency_unavailable");
    assert_eq!(server.script.asked().len(), 2);
    // 20 seconds for both, not for each.
    assert!(asked.elapsed() < Duration::from_secs(22));
}

#[tokio::test]
async fn a_ting_is_accepted_although_the_connection_broke() {
    let server = Server::start().await;
    let mut socket = WebSocket::connect(&server.client).await.unwrap();
    let id = socket.session_id().to_owned();
    socket.register(&["demo".into()], None).await.unwrap();
    server.script.plan("/v1/proofs/verify", &[Breaks]);
    let sent = server.send(&id, "one", json!({"task": "first"})).await;
    assert_eq!(server.script.asked().len(), 2);
    // The same key again gives the same ting.
    let same = server.send(&id, "one", json!({"task": "first"})).await;
    assert_eq!(sent.unwrap()["id"], same.unwrap()["id"]);

    server.script.plan("/v1/proofs/verify", &[Breaks, Breaks]);
    let refused = server.send(&id, "two", json!({"task": "second"})).await;
    assert_eq!(refused.unwrap_err().code, "dependency_unavailable");
    assert_eq!(server.script.asked().len(), 2);
}

#[tokio::test]
async fn a_sign_in_is_repeated_with_its_key_and_a_sign_out_is_not() {
    let server = Server::start().await;
    server.script.plan("/v1/oauth/token", &[Breaks]);
    let token = server.login().await;
    let key = Some("test-login-operation".to_owned());
    assert_eq!(server.script.asked(), [key.clone(), key]);

    // A sign-out has no key. A timer repeats it later.
    server.script.plan("/v1/oauth/revoke", &[Breaks]);
    server
        .client
        .json("DELETE", "/v1/session", None, Some(&token))
        .await
        .unwrap();
    assert_eq!(server.script.asked(), [None]);
}

#[tokio::test]
async fn a_timeout_and_a_refused_connection_are_not_broken_connections() {
    use std::io::ErrorKind;
    for (kind, broke) in [
        (ErrorKind::ConnectionReset, true),
        (ErrorKind::ConnectionAborted, true),
        (ErrorKind::BrokenPipe, true),
        (ErrorKind::UnexpectedEof, true),
        (ErrorKind::ConnectionRefused, false),
        (ErrorKind::TimedOut, false),
        (ErrorKind::InvalidData, false),
    ] {
        let error = std::io::Error::from(kind);
        assert_eq!(auth::connection_broke(&error), broke, "{kind:?}");
    }
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", silent.local_addr().unwrap());
    let http = reqwest::Client::builder()
        .use_preconfigured_tls(ting_client::tls::config())
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    let error = http.get(&url).send().await.unwrap_err();
    assert!(error.is_timeout() && !auth::connection_broke(&error));
    drop(silent);
    let error = http.get(&url).send().await.unwrap_err();
    assert!(error.is_connect() && !auth::connection_broke(&error));
}
