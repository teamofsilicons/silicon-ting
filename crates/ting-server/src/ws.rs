//! Live connections. Everything about them that matters is in the database, so a request on one
//! copy can reach a connection on another. The hub only knows the connections of this copy.
use crate::{
    Shared,
    auth::Principal,
    db,
    error::{Error, Result},
    store::{self, Direct, Written},
    validation as v,
};
use axum::{
    extract::ws::{CloseFrame, Message, WebSocket},
    http::{HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc, oneshot},
    time::Instant,
};

const CONTROL_QUEUE_CAPACITY: usize = 64;
const WRITE_DEADLINE: Duration = Duration::from_secs(5);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// WebSocket close code: the server restarts, connect again.
const RESTART: u16 = 1012;

/// The connections of this copy.
#[derive(Default)]
pub struct Hub {
    receivers: RwLock<HashMap<String, Arc<Receiver>>>,
}
#[derive(Default)]
struct Receiver {
    /// There may be something to send.
    wake: Notify,
    /// The watched inbox changed. Several changes at once give one message.
    inbox: Notify,
    close: Notify,
    /// Whose inbox this connection watches, and with which sign-in.
    watch: Mutex<Option<(String, String)>>,
    /// It is in the database.
    stored: AtomicBool,
}
impl Hub {
    fn add(&self, id: &str) -> Arc<Receiver> {
        let receiver = Arc::new(Receiver::default());
        let mut receivers = self.receivers.write().unwrap();
        receivers.insert(id.to_owned(), receiver.clone());
        receiver
    }
    fn remove(&self, id: &str) {
        self.receivers.write().unwrap().remove(id);
    }
    fn each(&self, act: impl Fn(&Receiver)) {
        for receiver in self.receivers.read().unwrap().values() {
            act(receiver);
        }
    }
    pub fn contains(&self, id: &str) -> bool {
        self.receivers.read().unwrap().contains_key(id)
    }
    pub fn is_empty(&self) -> bool {
        self.receivers.read().unwrap().is_empty()
    }
    /// The IDs of all connections that are in the database.
    pub fn stored(&self) -> Vec<String> {
        let receivers = self.receivers.read().unwrap();
        receivers
            .iter()
            .filter(|(_, receiver)| receiver.stored.load(Ordering::SeqCst))
            .map(|(id, _)| id.clone())
            .collect()
    }
    pub fn wake(&self, id: &str) {
        if let Some(receiver) = self.receivers.read().unwrap().get(id) {
            receiver.wake.notify_one();
        }
    }
    /// Every connection looks for work, and everybody who watches an inbox loads it again.
    pub fn wake_all(&self) {
        self.each(|receiver| {
            receiver.wake.notify_one();
            if receiver.watch.lock().unwrap().is_some() {
                receiver.inbox.notify_one();
            }
        });
    }
    /// A message from `db::wake` or `db::inbox_changed` of any copy.
    pub fn wake_up(&self, message: &str) {
        if let Some(id) = message.strip_prefix("r:") {
            self.wake(id);
        } else if let Some(recipient) = message.strip_prefix("i:") {
            self.each(|receiver| {
                let watch = receiver.watch.lock().unwrap();
                if watch.as_ref().is_some_and(|(id, _)| id == recipient) {
                    receiver.inbox.notify_one();
                }
            });
        }
    }
    /// Asks a connection to end. The client connects again by itself.
    pub fn close(&self, id: &str) {
        if let Some(receiver) = self.receivers.read().unwrap().get(id) {
            receiver.close.notify_one();
        }
    }
    pub fn close_all(&self) {
        self.each(|receiver| receiver.close.notify_one());
    }
    /// Closes all connections, spread over some time so that they do not all come back at once,
    /// and waits until their receivers are free.
    pub async fn close_slowly(&self, spread: Duration) {
        let ids: Vec<String> = self.receivers.read().unwrap().keys().cloned().collect();
        let start = Instant::now();
        for (n, id) in ids.iter().enumerate() {
            tokio::time::sleep_until(start + spread * n as u32 / ids.len() as u32).await;
            self.close(id);
        }
        while !self.is_empty() {
            // A connection that was still opening at first is asked here.
            self.close_all();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
fn err(request: Option<&str>, e: Error) -> Value {
    json!({"op":"error","request_id":request,"error":e.body["error"]})
}

/// A message, and where to say that it was written to the socket.
type Outgoing = (Value, oneshot::Sender<()>);
/// What a connection has to do next.
enum Work {
    /// Stored messages. They go out before any new offer.
    Events(Vec<(i64, Value)>),
    /// Sign-ins that ended without anybody telling this connection.
    Ended(Vec<String>),
    Offers {
        direct: Option<Direct>,
        hooks: Vec<Value>,
    },
}

/// Everything a connection does with the database and Accounts, one thing after the other.
struct Worker {
    app: Shared,
    rid: String,
    browser: Option<Principal>,
    me: Arc<Receiver>,
    output: mpsc::Sender<Outgoing>,
    /// Written to the socket, but not taken off the list yet because the database did not answer.
    unsaved: Vec<Written>,
    /// When to look again, even if nobody asks for it.
    again: Option<Instant>,
}
impl Worker {
    /// Returns once the message is written to the socket.
    async fn write(&self, value: Value) -> Result<()> {
        let gone = || Error::unavailable("The receiver is not consuming notifications.");
        let (written, done) = oneshot::channel();
        self.output
            .send((value, written))
            .await
            .map_err(|_| gone())?;
        done.await.map_err(|_| gone())
    }
    async fn handle(&mut self, b: &Value) -> Result<Value> {
        let app = self.app.clone();
        let rid = self.rid.clone();
        let request = v::string(b, "request_id", 100)?;
        let op = v::string(b, "op", 100)?;
        let mut response = match op {
            "send" => {
                v::fields(
                    b,
                    &["op", "request_id", "proof_token", "body"],
                    &["op", "request_id", "proof_token", "body"],
                )?;
                let mut h = HeaderMap::new();
                h.insert(
                    "authorization",
                    HeaderValue::from_str(&format!(
                        "Bearer {}",
                        v::string(b, "proof_token", 32768)?
                    ))
                    .map_err(|_| Error::invalid("Invalid proof header."))?,
                );
                let raw = b["body"]
                    .as_str()
                    .ok_or_else(|| Error::invalid("body must be the exact prepared JSON string."))?
                    .as_bytes();
                let body = v::parse(raw, 256 * 1024)?;
                let (_, mut result) = crate::app_call(&app, &h, "/v1/tings", raw, &body).await?;
                result["op"] = "accepted".into();
                result
            }
            "register" => {
                v::fields(
                    b,
                    &["op", "request_id", "session_token", "app_ids", "timezone"],
                    &["op", "request_id"],
                )?;
                let apps = if b.get("app_ids").is_some() {
                    v::ids(b, "app_ids", true)?
                } else {
                    Vec::new()
                };
                if apps.iter().any(|id| !v::app_id(id)) {
                    return Err(Error::invalid(
                        "app_ids must contain Silicon Apps application IDs.",
                    ));
                }
                let principal = if b.get("session_token").is_some() {
                    Some(
                        app.auth
                            .authenticate(v::string(b, "session_token", 32768)?, &HeaderMap::new())
                            .await?,
                    )
                } else if let Some(p) = &self.browser {
                    Some(app.auth.revalidate(p).await?)
                } else {
                    None
                };
                if principal.is_some() && !apps.is_empty() {
                    return Err(Error::invalid(
                        "Identified users authorize apps through subscriptions; omit app_ids when attaching an identity.",
                    ));
                }
                transaction!(app.db, |tx| {
                    if let Some(p) = &principal {
                        app.auth.hold_session(&mut tx, p).await?;
                        if b.get("timezone").is_some() {
                            let timezone = v::string(b, "timezone", 100)?;
                            app.store
                                .initialize_timezone(&mut tx, &p.context, &p.id, timezone)
                                .await?;
                        }
                        app.store.attach_receiver_session(&mut tx, &rid, p).await
                    } else {
                        if app.store.is_identified(&mut tx, &rid).await? {
                            return Err(Error::invalid(
                                "Identified sessions authorize apps through subscriptions.",
                            ));
                        }
                        if b.get("timezone").is_some() {
                            let timezone = v::string(b, "timezone", 100)?;
                            app.store
                                .initialize_timezone(
                                    &mut tx,
                                    "accounts",
                                    &format!("session:{rid}"),
                                    timezone,
                                )
                                .await?;
                        }
                        app.store.register_receiver_apps(&mut tx, &rid, &apps).await
                    }
                })?;
                if let Some(p) = &principal {
                    self.renewed(p);
                }
                json!({"op":"registered","session_id":rid,"for":principal.map(|p| p.id),"app_ids":apps})
            }
            "subscribe" => {
                v::fields(
                    b,
                    &[
                        "op",
                        "request_id",
                        "session_token",
                        "webhook_ids",
                        "timezone",
                    ],
                    &["op", "request_id", "session_token", "webhook_ids"],
                )?;
                let p = app
                    .auth
                    .authenticate(v::string(b, "session_token", 32768)?, &HeaderMap::new())
                    .await?;
                let ids = v::ids(b, "webhook_ids", true)?;
                transaction!(app.db, |tx| {
                    app.auth.hold_session(&mut tx, &p).await?;
                    if b.get("timezone").is_some() {
                        let timezone = v::string(b, "timezone", 100)?;
                        app.store
                            .initialize_timezone(&mut tx, &p.context, &p.id, timezone)
                            .await?;
                    }
                    app.store
                        .bind(&mut tx, &p, &rid, &ids, false, false)
                        .await?;
                    app.store.attach_receiver_session(&mut tx, &rid, &p).await
                })?;
                self.renewed(&p);
                // The database wake can race the listener during a restart.
                self.me.wake.notify_one();
                json!({"op":"subscribed","session_id":rid,"for":p.id,"webhook_ids":ids})
            }
            "watch_inbox" => {
                v::fields(
                    b,
                    &["op", "request_id", "session_token", "timezone"],
                    &["op", "request_id"],
                )?;
                let p = if let Some(p) = &self.browser {
                    app.auth.revalidate(p).await?
                } else {
                    app.auth
                        .authenticate(v::string(b, "session_token", 32768)?, &HeaderMap::new())
                        .await?
                };
                transaction!(app.db, |tx| {
                    app.auth.hold_session(&mut tx, &p).await?;
                    if b.get("timezone").is_some() {
                        let timezone = v::string(b, "timezone", 100)?;
                        app.store
                            .initialize_timezone(&mut tx, &p.context, &p.id, timezone)
                            .await?;
                    }
                    app.store.attach_receiver_session(&mut tx, &rid, &p).await
                })?;
                *self.me.watch.lock().unwrap() = Some((p.id, p.session));
                json!({"op":"watching_inbox","session_id":rid})
            }
            "unsubscribe" | "ack" => {
                if op == "ack" {
                    v::fields(
                        b,
                        &["op", "request_id", "webhook_id", "message_ids", "kind"],
                        &["op", "request_id", "webhook_id", "message_ids", "kind"],
                    )?
                } else {
                    v::fields(
                        b,
                        &["op", "request_id", "webhook_ids", "pause"],
                        &["op", "request_id", "webhook_ids"],
                    )?
                }
                let ids = if op == "ack" {
                    vec![v::string(b, "webhook_id", 255)?.to_string()]
                } else {
                    v::ids(b, "webhook_ids", false)?
                };
                let active =
                    transaction!(app.db, |tx| app.store.active_hooks(&mut tx, &rid).await)?;
                // Several hooks usually share one sign-in; Accounts is asked once for each.
                let mut principals: Vec<Principal> = vec![];
                for hid in &ids {
                    let (_, owner, session) = active
                        .iter()
                        .find(|(h, _, _)| h == hid)
                        .ok_or_else(Error::not_found)?;
                    let p = match principals.iter().find(|p| p.session == *session) {
                        Some(p) => p.clone(),
                        None => app.auth.authenticate_session(session).await?,
                    };
                    if *owner != p.id {
                        return Err(Error::not_found());
                    }
                    principals.push(p);
                }
                principals.dedup_by(|a, b| a.session == b.session);
                if op == "ack" {
                    let message_ids = v::ids(b, "message_ids", false)?;
                    let kind = v::string(b, "kind", 16)?;
                    transaction!(app.db, |tx| {
                        for p in &principals {
                            app.auth.check_session(&mut tx, p).await?;
                        }
                        let (ctx, owner, expired) = app
                            .store
                            .ack(&mut tx, &rid, &ids[0], &message_ids, kind)
                            .await?;
                        if expired {
                            app.store
                                .invalidate(&mut tx, &ctx, &owner, "preference_changed")
                                .await?;
                        }
                        if kind == "read" {
                            db::inbox_changed(&mut tx, &ctx, &owner).await?;
                        }
                        Ok(())
                    })?;
                    if kind == "read" {
                        // The next batch may go out now.
                        self.me.wake.notify_one();
                    }
                    json!({"op":"acked","message_ids":message_ids,"webhook_id":ids[0],"kind":kind})
                } else {
                    let pause = v::optional_bool(b, "pause")?.unwrap_or(false);
                    transaction!(app.db, |tx| {
                        for p in &principals {
                            app.auth.check_session(&mut tx, p).await?;
                        }
                        app.store.unsubscribe(&mut tx, &rid, &ids, pause).await
                    })?;
                    json!({"op":"unsubscribed","webhook_ids":ids})
                }
            }
            _ => return Err(Error::invalid("Unknown WebSocket operation.")),
        };
        response["request_id"] = request.into();
        Ok(response)
    }
    /// The account now uses this sign-in here, also for the inbox it watches.
    fn renewed(&self, p: &Principal) {
        if let Some((id, session)) = self.me.watch.lock().unwrap().as_mut()
            && *id == p.id
        {
            session.clone_from(&p.session);
        }
    }
    /// Asks Accounts whether the sign-ins of this connection are still good.
    async fn validate_authority(&self) -> Result<()> {
        let (app, rid) = (&self.app, &self.rid);
        let sign_ins = transaction!(app.db, |tx| app.store.receiver_sign_ins(&mut tx, rid).await)?;
        for (account, session) in sign_ins {
            let reason = match app.auth.authenticate_session(&session).await {
                Ok(p) if p.id == account => continue,
                Err(e) if e.status == 403 => "permission_changed",
                Err(e) if e.status != 401 => "authorization_unavailable",
                _ => "session_expired",
            };
            transaction!(app.db, |tx| {
                app.store
                    .end_session(&mut tx, &session, Some(rid), reason)
                    .await
            })?;
            self.me.wake.notify_one();
        }
        Ok(())
    }
    async fn look(&self) -> Result<Work> {
        let (app, rid) = (&self.app, &self.rid);
        transaction!(app.db, |tx| {
            let sign_ins = app.store.lock_receiver(&mut tx, rid).await?;
            let events = app.store.events(&mut tx, rid).await?;
            if !events.is_empty() {
                return Ok(Work::Events(events));
            }
            let ended = app.auth.ended_sessions(&mut tx, &sign_ins).await?;
            if !ended.is_empty() {
                return Ok(Work::Ended(ended));
            }
            let mut hooks = vec![];
            if app.practice {
                return Ok(Work::Offers {
                    direct: None,
                    hooks,
                });
            }
            let direct = app.store.offer_session(&mut tx, rid).await?;
            for hook in app.store.hooks_with_offers(&mut tx, rid).await? {
                hooks.extend(app.store.offer(&mut tx, rid, &hook).await?);
            }
            Ok(Work::Offers { direct, hooks })
        })
    }
    /// Takes what was written off the list. If the database does not answer, that happens before
    /// anything else is sent, so nothing goes out twice.
    async fn save_or_keep(&mut self) -> bool {
        while let Some(written) = self.unsaved.last() {
            let (app, rid) = (&self.app, &self.rid);
            let saved = transaction!(app.db, |tx| app.store.written(&mut tx, rid, written).await);
            if let Err(error) = saved {
                tracing::warn!(%error, "written notifications could not be saved yet");
                return false;
            }
            self.unsaved.pop();
        }
        true
    }
    /// Sends what waits for this connection. A failed write is `Err`: the connection is broken.
    /// When the database does not answer, the connection stays and tries again soon.
    async fn deliver(&mut self) -> Result<()> {
        self.again = Some(Instant::now() + Duration::from_secs(5));
        if !self.save_or_keep().await {
            return Ok(());
        }
        let work = match self.look().await {
            Ok(work) => work,
            Err(error) => {
                tracing::warn!(%error, "looking for notifications failed");
                return Ok(());
            }
        };
        let mut again = None;
        match work {
            Work::Events(events) => {
                let mut ids = vec![];
                for (id, value) in events {
                    if value["op"] == store::SIGNED_OUT {
                        self.signed_out(&value).await?;
                    } else {
                        self.write(value).await?;
                    }
                    ids.push(id);
                }
                self.unsaved.push(Written::events(ids));
                self.me.wake.notify_one();
            }
            Work::Ended(sessions) => {
                let app = &self.app;
                for session in sessions {
                    let ended = transaction!(app.db, |tx| app
                        .store
                        .end_session(&mut tx, &session, None, "session_expired")
                        .await);
                    if let Err(error) = ended {
                        tracing::warn!(%error, "ending a sign-in failed");
                        return Ok(());
                    }
                }
                self.me.wake.notify_one();
            }
            Work::Offers { direct, hooks } => {
                if let Some(direct) = direct {
                    self.write(direct.message).await?;
                    self.unsaved.push(direct.written);
                    if direct.more {
                        self.me.wake.notify_one();
                    }
                    self.save_or_keep().await;
                }
                if !hooks.is_empty() {
                    // Ten seconds without a confirmation, and they go out once more.
                    again = Some(Instant::now() + Duration::from_secs(11));
                }
                for offer in hooks {
                    self.write(offer).await?;
                }
            }
        }
        if self.save_or_keep().await {
            self.again = again;
        }
        Ok(())
    }
    /// A sign-in ended. Its hooks have been paused already; the watched inbox is left.
    async fn signed_out(&self, event: &Value) -> Result<()> {
        let watched = {
            let mut watch = self.me.watch.lock().unwrap();
            watch
                .take_if(|(_, session)| event["session"] == **session)
                .is_some()
        };
        if watched {
            self.write(json!({"op":"paused","webhook_ids":[],"reason":event["reason"]}))
                .await?;
        }
        Ok(())
    }
    // Requests and Accounts calls run separately so a slow authorization check cannot suspend liveness.
    async fn run(mut self, mut requests: mpsc::Receiver<Value>) -> Result<()> {
        let me = self.me.clone();
        let every = Duration::from_secs(30);
        let mut revalidate = tokio::time::interval_at(Instant::now() + every, every);
        revalidate.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let again = self.again.unwrap_or_else(Instant::now);
            tokio::select! {
                request = requests.recv() => {
                    let Some(body) = request else { return Ok(()) };
                    let id = body["request_id"].as_str();
                    let reply = match tokio::time::timeout(Duration::from_secs(30), self.handle(&body)).await {
                        Ok(Ok(reply)) => reply,
                        Ok(Err(error)) => err(id, error),
                        Err(_) => err(id, Error::unavailable("The operation timed out; its result may be uncertain.")),
                    };
                    self.write(reply).await?;
                }
                _ = me.wake.notified() => self.deliver().await?,
                _ = tokio::time::sleep_until(again), if self.again.is_some() => self.deliver().await?,
                _ = revalidate.tick() => {
                    if let Err(error) = self.validate_authority().await {
                        tracing::warn!(%error, "checking sign-ins failed");
                    }
                }
            }
        }
    }
}
async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(WRITE_DEADLINE, socket.send(message)).await,
        Ok(Ok(()))
    )
}

struct Heartbeat {
    pending: Option<Vec<u8>>,
    sequence: u64,
}
impl Heartbeat {
    fn new() -> Self {
        Self {
            pending: None,
            sequence: 0,
        }
    }
    fn ping(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_some() {
            return None;
        }
        self.sequence += 1;
        let payload = self.sequence.to_be_bytes().to_vec();
        self.pending = Some(payload.clone());
        Some(payload)
    }
    fn pong(&mut self, payload: &[u8]) {
        if self.pending.as_deref() == Some(payload) {
            self.pending = None;
        }
    }
}

pub async fn connection(app: Shared, mut socket: WebSocket, browser: Option<Principal>) {
    let rid = store::id("recv");
    let me = app.hub.add(&rid);
    let copy = app.copy.id();
    let stored = transaction!(app.db, |tx| {
        app.store
            .create_receiver_session(&mut tx, &copy, &rid)
            .await?;
        if let Some(p) = &browser {
            app.auth.hold_session(&mut tx, p).await?;
            app.store.attach_receiver_session(&mut tx, &rid, p).await?;
        }
        Ok(())
    });
    if let Err(error) = stored {
        tracing::warn!(%error, "receiver session initialization failed");
        app.hub.remove(&rid);
        return;
    }
    me.stored.store(true, Ordering::SeqCst);
    let (output, mut outgoing) = mpsc::channel::<Outgoing>(1);
    let (requests, incoming_requests) = mpsc::channel(CONTROL_QUEUE_CAPACITY);
    let worker = Worker {
        app: app.clone(),
        rid: rid.clone(),
        browser,
        me: me.clone(),
        output,
        unsaved: vec![],
        again: None,
    };
    let mut worker = tokio::spawn(async move {
        if let Err(error) = worker.run(incoming_requests).await {
            tracing::debug!(%error, "receiver worker closed");
        }
    });
    let greeting = json!({"op":"ready","session_id":rid,"receiver_id":rid,"protocol":"v1"});
    if send(&mut socket, Message::Text(greeting.to_string().into())).await {
        let mut heartbeat = Heartbeat::new();
        let mut ping =
            tokio::time::interval_at(Instant::now() + HEARTBEAT_INTERVAL, HEARTBEAT_INTERVAL);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = me.close.notified() => {
                    send(&mut socket, Message::Close(Some(CloseFrame {
                        code: RESTART, reason: "Connect again".into(),
                    }))).await;
                    break;
                }
                _ = ping.tick() => {
                    let Some(payload) = heartbeat.ping() else { break };
                    if !send(&mut socket, Message::Ping(payload.into())).await { break; }
                }
                incoming = socket.recv() => match incoming {
                    Some(Ok(Message::Text(text))) => {
                        match v::parse(text.as_bytes(), 1024 * 1024) {
                            Ok(body) => if requests.try_send(body).is_err() { break; },
                            Err(error) => {
                                if !send(&mut socket, Message::Text(err(None, error).to_string().into())).await { break; }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if !send(&mut socket, Message::Pong(payload)).await { break; }
                    }
                    Some(Ok(Message::Pong(payload))) => heartbeat.pong(&payload),
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(Message::Binary(_))) => {
                        send(&mut socket, Message::Close(Some(CloseFrame {
                            code: 1003, reason: "JSON text frames required".into(),
                        }))).await;
                        break;
                    }
                },
                // `None` means that the worker stopped.
                value = outgoing.recv() => {
                    let Some((value, written)) = value else { break };
                    if !send(&mut socket, Message::Text(value.to_string().into())).await { break; }
                    let _ = written.send(());
                }
                _ = me.inbox.notified() => {
                    let value = json!({"op":"inbox_changed"});
                    if !send(&mut socket, Message::Text(value.to_string().into())).await { break; }
                }
            }
        }
    }
    // The worker gets a moment to save what was written. Then its receiver is freed.
    drop((socket, requests, outgoing));
    if tokio::time::timeout(Duration::from_secs(1), &mut worker)
        .await
        .is_err()
    {
        worker.abort();
        let _ = worker.await;
    }
    let freed = transaction!(app.db, |tx| app.store.free_receiver(&mut tx, &rid).await);
    if let Err(error) = freed {
        // The next sweep finds it without a connection and tries again.
        tracing::error!(%error, "receiver cleanup failed");
    }
    app.hub.remove(&rid);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_matching_pong_keeps_session_alive() {
        let mut heartbeat = Heartbeat::new();
        let first = heartbeat.ping().unwrap();
        heartbeat.pong(b"unsolicited");
        assert!(heartbeat.ping().is_none());
        heartbeat.pong(&first);
        let second = heartbeat.ping().unwrap();
        assert_ne!(first, second);
        heartbeat.pong(&first);
        assert!(heartbeat.ping().is_none());
        heartbeat.pong(&second);
        assert!(heartbeat.ping().is_some());
    }

    /// A connection whose socket takes messages, or fails to write them.
    fn socket(works: bool) -> (mpsc::Sender<Outgoing>, tokio::task::JoinHandle<Vec<Value>>) {
        let (output, mut outgoing) = mpsc::channel::<Outgoing>(1);
        let written = tokio::spawn(async move {
            let mut values = vec![];
            while let Some((value, written)) = outgoing.recv().await {
                values.push(value);
                if works {
                    let _ = written.send(());
                } else {
                    break;
                }
            }
            values
        });
        (output, written)
    }
    #[tokio::test]
    async fn a_digest_that_could_not_be_written_stays_open() {
        let mut server = crate::tests::Server::start().await;
        // The sweep would free a receiver without a connection.
        server.timers.shutdown().await;
        let app = server.app.clone();
        let (receiver, session) = ("receiver", "sign-in");
        let p = Principal {
            context: "accounts".into(),
            id: crate::tests::ALICE.into(),
            kind: "carbon".into(),
            session: session.into(),
        };
        let from = crate::auth::AppAuthority {
            context: "accounts".into(),
            app_id: "demo".into(),
            expires_at: store::now() + 60,
        };
        let proof = crate::auth::Proof {
            context: "accounts".into(),
            app_id: "demo".into(),
            actor_id: p.id.clone(),
            expires_at: store::now() + 60,
        };
        let store = &app.store;
        run!(
            app.db,
            store.subscribe_app(&proof, &json!({"app_id":"demo"}))
        )
        .unwrap();
        let quiet = json!({"app_id":"demo","mode":"silent"});
        run!(app.db, store.preference(&p, &quiet, false)).unwrap();
        let token = server.login().await;
        let p = Principal {
            session: crate::auth::Auth::session_id(&token).unwrap(),
            ..p
        };
        let copy = app.copy.id();
        run!(app.db, store.create_receiver_session(&copy, receiver)).unwrap();
        run!(app.db, store.attach_receiver_session(receiver, &p)).unwrap();
        let ting = json!({"type":"demo.finished","for":p.id,"key":"quiet","data":{"task":"x"}});
        run!(app.db, store.send(&from, &ting)).unwrap();
        sqlx::query("UPDATE silent_schedules SET next_at=1")
            .execute(app.db.pool())
            .await
            .unwrap();
        store.queue_due_digests(&app.db, None).await.unwrap();
        let sent = || async {
            let sent: bool = sqlx::query_scalar("SELECT sent FROM silent_state")
                .fetch_one(app.db.pool())
                .await
                .unwrap();
            sent
        };
        for works in [false, true] {
            assert!(!sent().await);
            let (output, written) = socket(works);
            let mut worker = Worker {
                app: app.clone(),
                rid: receiver.into(),
                browser: None,
                me: Arc::new(Receiver::default()),
                output,
                unsaved: vec![],
                again: None,
            };
            assert_eq!(worker.deliver().await.is_ok(), works);
            drop(worker);
            assert_eq!(written.await.unwrap()[0]["op"], "silent_digest");
        }
        assert!(sent().await);
        assert!(
            run!(app.db, store.offer_session(receiver))
                .unwrap()
                .is_none()
        );
    }
}
