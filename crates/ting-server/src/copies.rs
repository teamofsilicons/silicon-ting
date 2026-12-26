//! What running copies of this server do for each other: say that they are alive, free the
//! receivers of a copy that is gone, wake connections, and share the work on timers.
use crate::{App, Shared, db, error::Result, store};
use std::{
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{
    task::JoinSet,
    time::{Instant, MissedTickBehavior},
};

/// How often a copy says that it is alive, looks for lost copies and starts due digests.
const OFTEN: Duration = Duration::from_secs(5);
/// How often it looks for open work itself. Wake-ups do that normally.
const SWEEP: Duration = Duration::from_secs(30);
/// After this long without a sign of life, the receivers of a copy are freed.
const GONE: Duration = Duration::from_secs(15);

/// This running copy. It has a new ID after each start, and after it lost contact for too long.
pub struct Copy(RwLock<String>);
impl Copy {
    pub async fn register(db: &db::Db) -> Result<Self> {
        let id = store::id("copy");
        insert(db, &id).await?;
        Ok(Self(RwLock::new(id)))
    }
    pub fn id(&self) -> String {
        self.0.read().unwrap().clone()
    }
    /// The last thing a copy does. Another one frees the receivers that are still there.
    pub async fn leave(&self, db: &db::Db) {
        let left = sqlx::query("DELETE FROM copies WHERE id=$1")
            .bind(self.id())
            .execute(db.pool())
            .await;
        if let Err(error) = left {
            tracing::warn!(%error, "could not remove this copy");
        }
    }
}
async fn insert(db: &db::Db, id: &str) -> Result<()> {
    sqlx::query("INSERT INTO copies(id) VALUES($1)")
        .bind(id)
        .execute(db.pool())
        .await?;
    Ok(())
}

/// Starts all timers. They stop when the returned set is dropped.
pub fn start(app: &Shared) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    tasks.spawn(stay_alive(app.clone()));
    tasks.spawn(listen(app.clone()));
    tasks.spawn(every(OFTEN, app, |app| async move {
        free_gone_copies(&app).await
    }));
    tasks.spawn(every(SWEEP, app, |app| async move { sweep(&app).await }));
    if app.practice {
        return tasks;
    }
    tasks.spawn(every(OFTEN, app, |app| async move {
        app.store.queue_due_digests(&app.db, None).await
    }));
    tasks.spawn(every(Duration::from_secs(30), app, |app| async move {
        app.auth.retry_revocations().await;
        Ok(())
    }));
    tasks.spawn(every(Duration::from_secs(3600), app, |app| async move {
        clean(&app).await
    }));
    tasks
}
fn every<F, W>(period: Duration, app: &Shared, work: F) -> impl Future<Output = ()> + use<F, W>
where
    F: Fn(Shared) -> W,
    W: Future<Output = Result<()>>,
{
    let app = Arc::clone(app);
    async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(error) = work(app.clone()).await {
                tracing::error!(%error, "work on a timer failed");
            }
        }
    }
}

async fn stay_alive(app: Shared) {
    let mut interval = tokio::time::interval(OFTEN);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last = Instant::now();
    loop {
        interval.tick().await;
        last = renew(&app, last).await;
    }
}
/// Renews this copy's row and returns when that last worked. If another copy may have freed the
/// receivers here, all connections close, and this copy goes on with a new ID.
pub async fn renew(app: &App, last: Instant) -> Instant {
    let started = Instant::now();
    let id = app.copy.id();
    let renewal = sqlx::query("UPDATE copies SET seen=now() WHERE id=$1")
        .bind(&id)
        .execute(app.db.pool());
    match tokio::time::timeout(OFTEN, renewal).await {
        Ok(Ok(done)) if done.rows_affected() == 1 => return started,
        Ok(Ok(_)) => {}
        _ if last.elapsed() < GONE => return last,
        _ => {}
    }
    tracing::warn!("this copy lost its place; its connections start again");
    let id = store::id("copy");
    *app.copy.0.write().unwrap() = id.clone();
    app.hub.close_all();
    // When this fails, the next renewal finds no row and tries again with another ID.
    if let Err(error) = insert(&app.db, &id).await {
        tracing::warn!(%error, "could not register this copy again");
    }
    started
}

/// Frees the receivers of copies that stopped without doing it themselves.
pub async fn free_gone_copies(app: &App) -> Result<()> {
    sqlx::query("DELETE FROM copies WHERE seen<now()-interval '15 seconds'")
        .execute(app.db.pool())
        .await?;
    let receivers: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM receiver_sessions s WHERE NOT EXISTS(SELECT 1 FROM copies c WHERE c.id=s.copy) LIMIT 1000",
    )
    .fetch_all(app.db.pool())
    .await?;
    for receiver in &receivers {
        transaction!(app.db, |tx| {
            // Another copy may be freeing the same ones.
            if db::try_lock_key(&mut tx, &["free", receiver]).await? {
                app.store.free_receiver(&mut tx, receiver).await?;
            }
            Ok(())
        })?;
    }
    if !receivers.is_empty() {
        tracing::info!(count = receivers.len(), "freed receivers of a stopped copy");
    }
    Ok(())
}
/// Finds work that no wake-up arrived for: one query for all connections of this copy.
pub async fn sweep(app: &App) -> Result<()> {
    let here = app.hub.stored();
    let receivers = app.store.receivers(&app.db, &app.copy.id()).await?;
    for receiver in here {
        if !receivers.iter().any(|(id, _)| *id == receiver) {
            app.hub.close(&receiver);
        }
    }
    for (receiver, work) in &receivers {
        if !app.hub.contains(receiver) {
            // Its connection ended while the database could not be reached.
            transaction!(app.db, |tx| app
                .store
                .free_receiver(&mut tx, receiver)
                .await)?;
        } else if *work {
            app.hub.wake(receiver);
        }
    }
    Ok(())
}

async fn listen(app: Shared) {
    loop {
        if let Err(error) = hear(&app).await {
            tracing::warn!(%error, "wake-ups from other copies stopped; connecting again");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
async fn hear(app: &App) -> Result<()> {
    let mut listener = app.db.listen().await?;
    // Wake-ups from before this moment may be lost, so every connection looks once.
    app.hub.wake_all();
    loop {
        match tokio::time::timeout(Duration::from_secs(30), listener.try_recv()).await {
            Ok(Ok(Some(wake_up))) => app.hub.wake_up(wake_up.payload()),
            Ok(Ok(None)) => return Err(crate::error::Error::unavailable("Connection lost.")),
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => {
                // It was quiet for long. A connection can also be dead without saying so.
                let question = sqlx::query("SELECT 1").execute(&mut listener);
                tokio::time::timeout(OFTEN, question)
                    .await
                    .map_err(|_| crate::error::Error::unavailable("Connection lost."))??;
            }
        }
    }
}

/// Deletes what is past its keeping time.
async fn clean(app: &App) -> Result<()> {
    app.store.add_missing_schedules(&app.db).await?;
    for (ctx, recipient) in app.store.expired_owners(&app.db).await? {
        transaction!(app.db, |tx| app
            .store
            .invalidate(&mut tx, &ctx, &recipient, "preference_changed")
            .await)?;
    }
    let removed = app.store.prune(&app.db).await?;
    if removed > 0 {
        tracing::info!(removed, "expired notification history");
    }
    Ok(())
}
