//! Signing in with a browser, from `session/login` to `session/callback`.
use super::*;
use crate::{
    tests::{Node, Server},
    upstream_tests::Trouble,
};
use reqwest::Response;

const PAGES: &str = "https://ting.company.test";

async fn server() -> Server {
    Server::start_with(|config| config.frontend_origin = PAGES.into()).await
}
async fn ask(node: &Node, path: &str, cookies: &str) -> Response {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let request = http.get(format!("{}/v1/{path}", node.client.origin));
    request.header("Cookie", cookies).send().await.unwrap()
}
fn set(answer: &Response) -> Vec<String> {
    let cookies = answer.headers().get_all("set-cookie").iter();
    cookies.map(|c| c.to_str().unwrap().to_owned()).collect()
}
fn pair(cookie: &str) -> &str {
    cookie.split(';').next().unwrap()
}
/// The session cookie that this answer hands out.
fn session(answer: &Response) -> Option<String> {
    let cookies = set(answer);
    let found = cookies.iter().find(|c| c.starts_with("ting_session="))?;
    Some(pair(found).to_owned())
}
fn leads_to(answer: &Response, page: &str) {
    assert_eq!(answer.status(), 303);
    assert_eq!(answer.headers()["location"], format!("{PAGES}{page}"));
}

/// A sign-in that a browser has started and Accounts has approved.
struct Started {
    location: String,
    cookies: Vec<String>,
    state: String,
    /// What the browser asks for when it comes back.
    back: String,
}
impl Started {
    /// `name=value` of its own cookie.
    fn cookie(&self) -> &str {
        pair(&self.cookies[0])
    }
    fn name(&self) -> &str {
        self.cookie().split_once('=').unwrap().0
    }
}
async fn start(node: &Node, query: &str, cookies: &str) -> Started {
    let answer = ask(node, &format!("session/login?{query}"), cookies).await;
    assert_eq!(answer.status(), 302);
    let location = answer.headers()["location"].to_str().unwrap().to_owned();
    let page = url::Url::parse(&location).unwrap();
    let (_, state) = page.query_pairs().find(|(k, _)| k == "state").unwrap();
    Started {
        cookies: set(&answer),
        back: format!("session/callback?code=code-{state}&state={state}"),
        state: state.into_owned(),
        location,
    }
}
async fn sessions(server: &Server) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM account_sessions")
        .fetch_one(server.app.db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_browser_sign_in_finishes_once() {
    let server = server().await;
    let nonce = "ab".repeat(32);
    for (query, page) in [
        ("next=/preferences".to_owned(), "/preferences".to_owned()),
        (
            format!("popup_nonce={nonce}"),
            format!("/?accounts_popup=complete&nonce={nonce}&result=ok"),
        ),
    ] {
        let started = start(&server, &query, "").await;
        let first = ask(&server, &started.back, started.cookie()).await;
        leads_to(&first, &page);
        let mine = session(&first).expect("the first answer signs the browser in");
        let gone = format!("{}=", started.name());
        assert!(
            set(&first)
                .iter()
                .any(|c| pair(c) == gone && c.contains("Max-Age=0"))
        );
        // The browser asks twice, the person reloads, or reloads after signing out.
        for cookies in [started.cookie(), &mine, ""] {
            let again = ask(&server, &started.back, cookies).await;
            assert_eq!(session(&again), None, "a finished sign-in signs nobody in");
            leads_to(&again, &page);
            assert!(set(&again).is_empty());
        }
        assert_eq!(ask(&server, "me", &mine).await.status(), 200);
        let left: String = sqlx::query_scalar("SELECT next FROM login_attempts WHERE id=$1")
            .bind(&started.state)
            .fetch_one(server.app.db.pool())
            .await
            .unwrap();
        let left: Value = serde_json::from_str(&left).unwrap();
        assert_eq!(left["verifier"], "");
    }
    assert_eq!(sessions(&server).await, 2);
    assert_eq!(server.logins.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_browser_cookie_is_separate_from_the_state() {
    let server = server().await;
    let started = start(&server, "next=/inbox", "").await;
    let (name, secret) = started.cookie().split_once('=').unwrap();
    assert!(
        !started.location.contains(secret),
        "the cookie's value is in no address"
    );
    assert_eq!(
        started.cookies,
        [format!(
            "{name}={secret}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=600"
        )]
    );
    assert!(name.starts_with("__Host-"));
    let row: String =
        sqlx::query_scalar("SELECT row_to_json(login_attempts)::text FROM login_attempts")
            .fetch_one(server.app.db.pool())
            .await
            .unwrap();
    let digest = auth::hash(secret.as_bytes());
    assert!(!row.contains(secret) && row.contains(&digest));
    let state = &started.state;
    let denied = format!("session/callback?error=access_denied&state={state}");
    for cookies in [
        String::new(),
        format!("ting_login={state}"),
        format!("{name}={state}"),
        format!("{name}="),
        format!("{name}={digest}"),
    ] {
        for path in [&started.back, &denied] {
            let answer = ask(&server, path, &cookies).await;
            assert_eq!(answer.status(), 400);
            assert!(set(&answer).is_empty());
            assert!(!answer.text().await.unwrap().contains(secret));
        }
    }
    assert_eq!(server.logins.load(Ordering::SeqCst), 0);
    let answer = ask(&server, &started.back, started.cookie()).await;
    leads_to(&answer, "/inbox");
    assert!(session(&answer).is_some());
}

#[tokio::test]
async fn two_tabs_sign_in_side_by_side() {
    let server = server().await;
    let one = start(&server, "next=/inbox", "").await;
    let two = start(&server, "next=/apps", one.cookie()).await;
    assert_eq!(two.cookies.len(), 1, "the second leaves the first alone");
    let both = format!("{}; {}", one.cookie(), two.cookie());
    let answer = ask(&server, &one.back, &both).await;
    leads_to(&answer, "/inbox");
    let first = session(&answer).unwrap();
    let cookies = format!("{}; {first}", two.cookie());
    let answer = ask(&server, &two.back, &cookies).await;
    leads_to(&answer, "/apps");
    let second = session(&answer).unwrap();
    assert_ne!(first, second);
    let answer = ask(&server, &one.back, &second).await;
    assert_eq!(session(&answer), None, "a reload keeps the newer session");

    // Of many that nobody finishes, the browser keeps the newest three.
    let mut kept: Vec<String> = vec![];
    for n in 0..5 {
        let next = start(&server, "next=/", &kept.join("; ")).await;
        assert_eq!(next.cookies.len(), if n < 3 { 1 } else { 2 });
        for gone in &next.cookies[1..] {
            let oldest = kept.remove(0);
            assert_eq!(
                pair(gone),
                format!("{}=", oldest.split_once('=').unwrap().0)
            );
            assert!(gone.contains("Max-Age=0"));
        }
        kept.push(next.cookie().to_owned());
    }
}

#[tokio::test]
async fn two_copies_finish_a_browser_sign_in_once() {
    let server = server().await;
    let other = server.another_copy().await;
    let started = start(&server, "next=/inbox", "").await;
    let answers = futures_util::future::join_all((0..8).map(|n| {
        let node: &Node = if n % 2 == 0 { &server } else { &other };
        ask(node, &started.back, started.cookie())
    }))
    .await;
    answers.iter().for_each(|r| leads_to(r, "/inbox"));
    assert_eq!(answers.iter().filter_map(session).count(), 1);
    assert_eq!(sessions(&server).await, 1);
    assert_eq!(server.logins.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_lost_answer_is_asked_for_again() {
    let server = server().await;
    let started = start(&server, "next=/inbox", "").await;
    // Later, Accounts refuses one of two that ask at the same moment.
    let busy = Trouble::Answers(StatusCode::CONFLICT);
    let lost = [Trouble::LosesAnswer, Trouble::LosesAnswer, busy];
    server.script.plan("/v1/oauth/token", &lost);
    let answer = ask(&server, &started.back, started.cookie()).await;
    assert_eq!(answer.status(), 503);
    assert!(set(&answer).is_empty());
    assert_eq!(sessions(&server).await, 0);
    // The person reloads, and the browser asks twice.
    let (one, two) = tokio::join!(
        ask(&server, &started.back, started.cookie()),
        ask(&server, &started.back, started.cookie()),
    );
    leads_to(&one, "/inbox");
    leads_to(&two, "/inbox");
    assert_eq!([one, two].iter().filter_map(session).count(), 1);
    assert_eq!(sessions(&server).await, 1);
    let keys = server.script.asked();
    assert!(keys.len() > 2 && keys[0].is_some());
    assert!(keys.iter().all(|key| *key == keys[0]));
}

#[tokio::test]
async fn a_sign_in_from_the_version_before_starts_again() {
    let server = server().await;
    let attempt = json!({"next": "/inbox", "verifier": "v", "popup_nonce": null});
    let state = server
        .app
        .store
        .login_attempt(&server.app.db, &attempt.to_string())
        .await
        .unwrap();
    let back = format!("session/callback?code=code&state={state}");
    let answer = ask(&server, &back, &format!("ting_login={state}")).await;
    assert_eq!(answer.status(), 400);
    assert!(set(&answer).is_empty());
    assert!(
        answer
            .text()
            .await
            .unwrap()
            .contains("Start sign-in again.")
    );
    assert_eq!(server.logins.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_sign_in_returns_only_to_a_path_of_the_page() {
    let server = server().await;
    for next in [
        "",
        "inbox",
        "https://evil.example",
        "//evil.example",
        "/%5Cevil.example",
        "/%09/evil.example",
        "/a%0D%0Ab",
        "@evil.example",
        ".evil.example",
    ] {
        let answer = ask(&server, &format!("session/login?next={next}"), "").await;
        assert_eq!(answer.status(), 400, "{next}");
        assert!(set(&answer).is_empty());
    }
    let started = start(&server, "next=/inbox%3Fa=%25C3%25A9%23b", "").await;
    let answer = ask(&server, &started.back, started.cookie()).await;
    leads_to(&answer, "/inbox?a=%C3%A9#b");
}
