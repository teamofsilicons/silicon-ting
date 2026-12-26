//! Several copies of the server on one database.
use super::*;
use crate::tests::{ALICE, Node, Server};
use std::time::Instant;
use ting_client::websocket::{Event, WebSocket};

async fn within<T>(seconds: u64, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), work)
        .await
        .expect("This took too long")
}
/// The next event that is not about the inbox.
async fn next(socket: &mut WebSocket) -> Event {
    within(10, async {
        loop {
            match socket.next_event().await.unwrap() {
                Event::InboxChanged {} => {}
                event => return event,
            }
        }
    })
    .await
}
async fn nothing_for(socket: &mut WebSocket, time: Duration) {
    let until = Instant::now() + time;
    while let Ok(event) = tokio::time::timeout(
        until.saturating_duration_since(Instant::now()),
        socket.next_event(),
    )
    .await
    {
        assert!(matches!(event, Ok(Event::InboxChanged {})), "{event:?}");
    }
}
fn ids(tings: &[Value]) -> Vec<String> {
    let id = |ting: &Value| ting["id"].as_str().unwrap().to_owned();
    tings.iter().map(id).collect()
}
/// Signs Alice in and lets the app "demo" notify her.
async fn alice(server: &Server) -> String {
    let allowed = server.client.json(
        "POST",
        "/v1/subscriptions",
        Some(json!({"app_id": "demo"})),
        Some("sap_user"),
    );
    allowed.await.unwrap();
    server.login().await
}
async fn to_alice(node: &Node, key: &str) -> Value {
    let body = json!({"type": "demo.finished", "for": ALICE, "key": key, "data": {"task": key}});
    let sent = node
        .client
        .json("POST", "/v1/tings", Some(body), Some("sap_test"));
    sent.await.unwrap()
}
async fn hook(node: &Node, token: &str, receiver: &str, key: &str) -> String {
    let created = node.client.request(
        "POST",
        "/v1/webhooks",
        Some(json!({"receiver_id": receiver}).to_string().into_bytes()),
        Some(token),
        Some(key),
    );
    created.await.unwrap()["id"].as_str().unwrap().to_owned()
}
async fn number(server: &Node, sql: &'static str) -> i64 {
    let row = sqlx::query_scalar(sql).fetch_one(server.app.db.pool());
    row.await.unwrap()
}
async fn change(server: &Server, sql: &'static str) {
    sqlx::query(sql)
        .execute(server.app.db.pool())
        .await
        .unwrap();
}

/// Sends 200 tings at once, half of them through each copy. Returns their IDs, oldest first.
async fn send_many(first: &Node, second: &Node, name: &str) -> Vec<String> {
    let mut sending = tokio::task::JoinSet::new();
    for n in 0..MANY {
        let node = if n % 2 == 0 { first } else { second };
        let client = node.client.clone();
        let key = format!("{name}-{n}");
        sending.spawn(async move {
            let body =
                json!({"type": "demo.finished", "for": ALICE, "key": key, "data": {"task": key}});
            let sent = client.json("POST", "/v1/tings", Some(body), Some("sap_test"));
            let sent = sent.await.unwrap();
            (
                sent["created_at"].as_str().unwrap().to_owned(),
                sent["id"].as_str().unwrap().to_owned(),
            )
        });
    }
    let mut sent = sending.join_all().await;
    sent.sort();
    let times: std::collections::HashSet<_> = sent.iter().map(|(created, _)| created).collect();
    assert_eq!(times.len(), MANY, "each ting has a time of its own");
    sent.into_iter().map(|(_, id)| id).collect()
}
const MANY: usize = 200;

#[tokio::test(flavor = "multi_thread")]
async fn parallel_sends_through_both_copies_arrive_complete_and_in_order() {
    let first = Server::start().await;
    let second = first.another_copy().await;
    let token = alice(&first).await;
    let mut socket = WebSocket::connect(&first.client).await.unwrap();
    socket.subscribe(&token, &[]).await.unwrap();
    let session = async {
        let mut got = vec![];
        while got.len() < MANY {
            match next(&mut socket).await {
                Event::Tings { tings, .. } => got.extend(ids(&tings)),
                event => panic!("{event:?}"),
            }
        }
        got
    };
    let sends = send_many(&first, &second, "session");
    let (sent, got) = within(60, async { tokio::join!(sends, session) }).await;
    assert_eq!(got, sent);
    nothing_for(&mut socket, Duration::from_millis(300)).await;
    change(&first, "UPDATE tings SET read=true").await;

    let hook = hook(&second, &token, socket.session_id(), "order").await;
    let destination = async {
        let mut got = vec![];
        while got.len() < MANY {
            match next(&mut socket).await {
                Event::Tings {
                    webhook_id: Some(id),
                    tings,
                    ..
                } => {
                    assert_eq!(id, hook);
                    let batch = ids(&tings);
                    socket.ack(&hook, &batch, "delivery").await.unwrap();
                    socket.ack(&hook, &batch, "read").await.unwrap();
                    got.extend(batch);
                }
                // The connection also gets those that the hook has not read yet.
                Event::Tings { .. } => {}
                event => panic!("{event:?}"),
            }
        }
        got
    };
    let sends = send_many(&first, &second, "hook");
    let (sent, got) = within(60, async { tokio::join!(sends, destination) }).await;
    assert_eq!(got, sent);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_key_on_both_copies_gives_one_ting() {
    let first = Server::start().await;
    let second = first.another_copy().await;
    alice(&first).await;
    for round in 0..20 {
        let key = format!("same-{round}");
        let (a, b) = tokio::join!(to_alice(&first, &key), to_alice(&second, &key));
        assert_eq!(a, b);
    }
    assert_eq!(number(&first, "SELECT count(*) FROM tings").await, 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_login_on_both_copies_asks_accounts_once() {
    let first = Server::start().await;
    let second = first.another_copy().await;
    let (a, b) = tokio::join!(first.login(), second.login());
    assert_eq!(a, b);
    assert_eq!(first.logins.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_copy_pauses_receivers_on_another() {
    let first = Server::start().await;
    let second = first.another_copy().await;
    let token = alice(&first).await;
    let mut socket = WebSocket::connect(&first.client).await.unwrap();
    socket.watch_inbox(&token).await.unwrap();
    let receiver = socket.session_id().to_owned();
    let detached = hook(&second, &token, &receiver, "detached").await;
    let kept = hook(&second, &token, &receiver, "kept").await;

    let path = format!("/v1/webhooks/{detached}");
    let removed = second.client.json("DELETE", &path, None, Some(&token));
    removed.await.unwrap();
    match next(&mut socket).await {
        Event::Paused {
            webhook_ids,
            reason,
        } => {
            assert_eq!(webhook_ids, [detached]);
            assert_eq!(reason, "hook_detached");
        }
        event => panic!("{event:?}"),
    }

    let out = second
        .client
        .json("DELETE", "/v1/session", None, Some(&token));
    out.await.unwrap();
    // First the hook, then the inbox that this connection watches.
    for expected in [vec![kept], vec![]] {
        match next(&mut socket).await {
            Event::Paused {
                webhook_ids,
                reason,
            } => {
                assert_eq!(webhook_ids, expected);
                assert_eq!(reason, "session_expired");
            }
            event => panic!("{event:?}"),
        }
    }
    let connected = "SELECT count(*) FROM hooks WHERE receiver IS NOT NULL";
    assert_eq!(number(&first, connected).await, 0);
    to_alice(&second, "after").await;
    nothing_for(&mut socket, Duration::from_millis(500)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_created_through_one_copy_works_on_another() {
    let first = Server::start().await;
    let second = first.another_copy().await;
    let token = alice(&first).await;
    to_alice(&second, "earlier").await;
    let mut socket = WebSocket::connect(&first.client).await.unwrap();
    let receiver = socket.session_id().to_owned();
    // Before the connection signed in, nobody can give it a hook.
    let refused = second.client.request(
        "POST",
        "/v1/webhooks",
        Some(json!({"receiver_id": receiver}).to_string().into_bytes()),
        Some(&token),
        Some("refused"),
    );
    assert_eq!(refused.await.unwrap_err().code, "permission_denied");
    socket.subscribe(&token, &[]).await.unwrap();
    let hook = hook(&second, &token, &receiver, "hook").await;
    match next(&mut socket).await {
        Event::Tings {
            webhook_id, tings, ..
        } => {
            assert_eq!(webhook_id, Some(hook));
            assert_eq!(tings[0]["key"], "earlier");
        }
        event => panic!("{event:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn receivers_of_a_stopped_copy_are_freed_by_another() {
    let mut first = Server::start().await;
    let second = first.another_copy().await;
    let token = alice(&first).await;
    let mut old = WebSocket::connect(&first.client).await.unwrap();
    old.subscribe(&token, &[]).await.unwrap();
    let hook = hook(&first, &token, old.session_id(), "hook").await;
    let sent = to_alice(&second, "open").await;
    // Both, for the connection itself and for its hook, arrive but are never confirmed.
    for _ in 0..2 {
        assert!(matches!(next(&mut old).await, Event::Tings { .. }));
    }

    // The first copy hangs: it does not renew its row any more.
    first.timers.abort_all();
    let mine = first.app.copy.id();
    sqlx::query("UPDATE copies SET seen=now()-interval '20 seconds' WHERE id=$1")
        .bind(&mine)
        .execute(first.app.db.pool())
        .await
        .unwrap();
    within(10, async {
        while number(&first, "SELECT count(*) FROM receiver_sessions").await > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let state: (String, Option<String>) = sqlx::query_as("SELECT state,receiver FROM hooks")
        .fetch_one(first.app.db.pool())
        .await
        .unwrap();
    assert_eq!(state, ("disconnected".into(), None));

    let mut new = WebSocket::connect(&second.client).await.unwrap();
    new.subscribe(&token, std::slice::from_ref(&hook))
        .await
        .unwrap();
    match next(&mut new).await {
        Event::Tings {
            webhook_id, tings, ..
        } => {
            assert_eq!(webhook_id.as_deref(), Some(hook.as_str()));
            assert_eq!(tings[0]["id"], sent["id"]);
        }
        event => panic!("{event:?}"),
    }

    // When it runs again, nothing that it still does counts any more.
    let late = [sent["id"].as_str().unwrap().to_owned()];
    old.ack(&hook, &late, "read").await.unwrap_err();
    let open = "SELECT count(*) FROM deliveries WHERE NOT read";
    assert_eq!(number(&first, open).await, 1);
    // It starts over with a new ID and lets its clients connect again.
    copies::renew(&first.app, tokio::time::Instant::now()).await;
    assert_ne!(first.app.copy.id(), mine);
    within(5, async { while old.next_event().await.is_ok() {} }).await;
    let mut back = WebSocket::connect(&first.client).await.unwrap();
    back.register(&[], Some(&token)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_due_digest_goes_out_once() {
    let first = Server::start().await;
    let second = first.another_copy().await;
    let token = alice(&first).await;
    let quiet = second.client.json(
        "PUT",
        "/v1/preferences",
        Some(json!({"app_id": "demo", "mode": "silent"})),
        Some(&token),
    );
    quiet.await.unwrap();
    let mut socket = WebSocket::connect(&first.client).await.unwrap();
    socket.subscribe(&token, &[]).await.unwrap();
    let hook = hook(&second, &token, socket.session_id(), "hook").await;
    let sent = to_alice(&second, "quiet").await;
    assert_eq!(sent["silent"], true);
    nothing_for(&mut socket, Duration::from_millis(300)).await;

    change(
        &first,
        "UPDATE silent_schedules SET next_at=extract(epoch FROM now())::bigint-1",
    )
    .await;
    let (a, b) = tokio::join!(
        first.app.store.queue_due_digests(&first.app.db, None),
        second.app.store.queue_due_digests(&second.app.db, None)
    );
    a.unwrap();
    b.unwrap();
    let mut got = vec![];
    for _ in 0..2 {
        match next(&mut socket).await {
            Event::SilentDigest {
                webhook_id, tings, ..
            } => {
                assert_eq!(ids(&tings), [sent["id"].as_str().unwrap()]);
                if let Some(hook) = &webhook_id {
                    let read = ids(&tings);
                    socket.ack(hook, &read, "read").await.unwrap();
                }
                got.push(webhook_id);
            }
            event => panic!("{event:?}"),
        }
    }
    got.sort();
    assert_eq!(got, [None, Some(hook)]);
    // Longer than the timers of both copies need to look again.
    nothing_for(&mut socket, Duration::from_secs(6)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_wake_up_is_found_by_the_sweep() {
    let mut first = Server::start().await;
    let second = first.another_copy().await;
    let token = alice(&first).await;
    let mut socket = WebSocket::connect(&first.client).await.unwrap();
    socket.register(&[], Some(&token)).await.unwrap();
    // This copy hears nothing now.
    first.timers.shutdown().await;
    let sent = to_alice(&second, "lost").await;
    nothing_for(&mut socket, Duration::from_millis(500)).await;
    copies::sweep(&first.app).await.unwrap();
    match next(&mut socket).await {
        Event::Tings { tings, .. } => assert_eq!(tings[0]["id"], sent["id"]),
        event => panic!("{event:?}"),
    }
    // The other way round: what the database does not know any more is closed.
    change(&first, "DELETE FROM receiver_sessions").await;
    copies::sweep(&first.app).await.unwrap();
    within(5, async {
        while socket.next_event().await.is_ok() {}
        while socket.is_connected() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inbox_hints_reach_connections_on_every_copy() {
    let first = Server::start().await;
    let second = first.another_copy().await;
    let token = alice(&first).await;
    let mut socket = WebSocket::connect(&first.client).await.unwrap();
    socket.watch_inbox(&token).await.unwrap();
    let sent = to_alice(&second, "hint").await;
    let (mut hint, mut ting) = (false, false);
    within(5, async {
        while !(hint && ting) {
            match socket.next_event().await.unwrap() {
                Event::InboxChanged {} => hint = true,
                Event::Tings { .. } => ting = true,
                event => panic!("{event:?}"),
            }
        }
    })
    .await;
    let read = second.client.json(
        "POST",
        "/v1/inbox/read",
        Some(json!({"message_ids": [sent["id"]]})),
        Some(&token),
    );
    read.await.unwrap();
    let event = within(5, socket.next_event()).await.unwrap();
    assert!(matches!(event, Event::InboxChanged {}), "{event:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_do_not_repeat_or_skip_when_new_tings_arrive() {
    let first = Server::start().await;
    let second = first.another_copy().await;
    let token = alice(&first).await;
    let mut sent = vec![];
    for n in 0..5 {
        sent.push(to_alice(&second, &format!("page-{n}")).await["id"].clone());
    }
    sent.reverse();
    let (mut got, mut path) = (vec![], "/v1/inbox?limit=2".to_owned());
    for page in 0..3 {
        let node = if page % 2 == 0 { &*first } else { &second };
        let list = node.client.json("GET", &path, None, Some(&token));
        let list = list.await.unwrap();
        got.extend(ids(list["items"].as_array().unwrap()));
        to_alice(&first, &format!("later-{page}")).await;
        if let Some(cursor) = list["next_cursor"].as_str() {
            path = format!("/v1/inbox?limit=2&cursor={cursor}");
        }
    }
    assert_eq!(json!(got), json!(sent));
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_finishes_connections_and_frees_the_receivers() {
    let server = Server::start().await;
    let token = alice(&server).await;
    let db = db::Db::new(&server.database.url, 5).unwrap();
    let mut config = server.app.config.clone();
    config.drain = Duration::from_secs(2);
    let app = App::new(config, db).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let client = ting_client::Client::new(&origin).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(serve(app.clone(), listener, async {
        let _ = stopped.await;
    }));
    let mut sockets = vec![];
    for _ in 0..3 {
        let mut socket = WebSocket::connect(&client).await.unwrap();
        socket.register(&[], Some(&token)).await.unwrap();
        sockets.push(socket);
    }
    let ready = || async {
        let answer = reqwest::get(format!("{origin}/readyz")).await.unwrap();
        answer.status().as_u16()
    };
    assert_eq!(ready().await, 200);
    stop.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(ready().await, 503);
    // It still answers while the load balancer learns about it.
    let me = client.json("GET", "/v1/me", None, Some(&token));
    me.await.unwrap();
    within(20, running).await.unwrap().unwrap();
    for mut socket in sockets {
        within(1, async { while socket.next_event().await.is_ok() {} }).await;
    }
    let left = "SELECT count(*) FROM receiver_sessions";
    assert_eq!(number(&server, left).await, 0);
    assert_eq!(number(&server, "SELECT count(*) FROM copies").await, 1);
}

#[tokio::test]
async fn an_unprepared_database_is_refused() {
    let database = crate::testing::TestDatabase::empty().await;
    let refused = database.require_migrated().await.unwrap_err();
    assert!(refused.to_string().contains("ting-server migrate"));
    let prefixes = namespaces::Prefixes::default();
    // Twice, as with every new version.
    for _ in 0..2 {
        migrate(&database, &prefixes).await.unwrap();
    }
    database.require_migrated().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_practice_copy_keeps_everything_to_itself() {
    let first = Server::start().await;
    let token = alice(&first).await;
    let mut real = WebSocket::connect(&first.client).await.unwrap();
    real.subscribe(&token, &[]).await.unwrap();
    let hook = hook(&first, &token, real.session_id(), "hook").await;
    drop(real);
    change(
        &first,
        "INSERT INTO data_moves(summary) VALUES('{\"practice\":true}')",
    )
    .await;
    let practice = first.another_copy().await;
    assert!(practice.app.practice);
    let mut socket = WebSocket::connect(&practice.client).await.unwrap();
    within(10, async {
        // Until the first connection is freed, the hook is still taken.
        while socket
            .subscribe(&token, std::slice::from_ref(&hook))
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    // It takes everything that apps send, and shows it in the inbox.
    let sent = to_alice(&practice, "practice").await;
    let inbox = practice.client.json("GET", "/v1/inbox", None, Some(&token));
    assert_eq!(inbox.await.unwrap()["items"][0]["id"], sent["id"]);
    copies::sweep(&practice.app).await.unwrap();
    nothing_for(&mut socket, Duration::from_secs(2)).await;
    let offered = "SELECT count(*) FROM deliveries WHERE offered";
    assert_eq!(number(&practice, offered).await, 0);
}
