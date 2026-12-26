use super::*;
use crate::{namespaces::Prefixes, testing::TestDatabase};

fn principal(owner: &str) -> Principal {
    Principal {
        context: "accounts".into(),
        id: owner.into(),
        kind: "carbon".into(),
        session: format!("auth-{owner}"),
    }
}
fn app() -> AppAuthority {
    AppAuthority {
        context: "accounts".into(),
        app_id: "demo".into(),
        expires_at: now() + 3600,
    }
}
async fn empty() -> (TestDatabase, Store) {
    let prefixes = Prefixes::default();
    let db = TestDatabase::new(&prefixes).await;
    change(&db, "INSERT INTO copies(id) VALUES($1)", "copy").await;
    (db, Store::new(&prefixes))
}
/// Changes something that no function of the store changes.
async fn change(db: &Db, sql: &'static str, value: &str) {
    let done = sqlx::query(sql).bind(value).execute(db.pool()).await;
    assert_eq!(done.unwrap().rows_affected(), 1);
}
async fn fixture() -> (TestDatabase, Store, Principal, String) {
    let (db, store) = empty().await;
    let p = principal("alice");
    run!(db, store.register_type(&p,"demo",&json!({"type":"demo.buildDone","description":"Build completed","schema":{"type":"object","properties":{"n":{"type":"integer"}},"required":["n"],"additionalProperties":false}}), None)).unwrap();
    let proof = Proof {
        context: p.context.clone(),
        app_id: "demo".into(),
        actor_id: p.id.clone(),
        expires_at: now() + 3600,
    };
    let (_, grant) = run!(db, store.subscribe_app(&proof, &json!({"app_id":"demo"}))).unwrap();
    (db, store, p, grant["id"].as_str().unwrap().into())
}
fn body(key: &str) -> Value {
    json!({"type":"demo.buildDone","for":"alice","key":key,"data":{"n":1}})
}
async fn attach(db: &Db, store: &Store, p: &Principal, id: &str) {
    run!(db, store.create_receiver_session("copy", id)).unwrap();
    run!(db, store.attach_receiver_session(id, p)).unwrap();
}
async fn due(db: &Db, store: &Store, p: &Principal, at: i64) {
    run!(db, store.silent_schedule(p)).unwrap();
    sqlx::query("UPDATE silent_schedules SET next_at=$1 WHERE ctx=$2 AND recipient=$3")
        .bind(at)
        .bind(&p.context)
        .bind(&p.id)
        .execute(db.pool())
        .await
        .unwrap();
    store.queue_due_digests(db, Some(at)).await.unwrap();
}
/// What a connection gets next. It is written to the socket at once.
async fn take(db: &Db, store: &Store, receiver: &str) -> Result<Option<Value>> {
    let Some(direct) = run!(db, store.offer_session(receiver))? else {
        return Ok(None);
    };
    run!(db, store.written(receiver, &direct.written))?;
    Ok(Some(direct.message))
}

#[tokio::test]
async fn schemas_are_public_editable_and_enforced_without_breaking_retries() {
    let (db, store, p, _) = fixture().await;
    assert_eq!(
        run!(db, store.types_for_app("demo")).unwrap()[0]["schema"]["required"],
        json!(["n"])
    );
    let accepted = run!(db, store.send(&app(), &body("first"))).unwrap();
    let mut invalid = body("bad");
    invalid["data"]["n"] = "wrong".into();
    assert!(run!(db, store.send(&app(), &invalid)).is_err());
    run!(
        db,
        store.register_type(
            &p,
            "demo",
            &json!({"schema":{"type":"object","required":["changed"]}}),
            Some("demo.buildDone")
        )
    )
    .unwrap();
    assert_eq!(
        run!(db, store.send(&app(), &body("first"))).unwrap(),
        (200, accepted.1)
    );
    assert!(run!(db, store.send(&app(), &body("new"))).is_err());
    assert!(
        run!(
            db,
            store.register_type(
                &p,
                "demo",
                &json!({"type":"demo.nested.event","description":"Old","schema":{}}),
                None
            )
        )
        .is_err()
    );
    assert!(run!(db, store.register_type(&p,"demo",&json!({"type":"demo.remote","description":"Bad","schema":{"$ref":"https://example.com/schema"}}), None)).is_err());
    assert!(
        run!(
            db,
            store.register_type(
                &p,
                "demo",
                &json!({"type":"demo.invalid","description":"Bad","schema":{"type":"nonsense"}}),
                None
            )
        )
        .is_err()
    );
}

#[tokio::test]
async fn sessions_fan_out_and_target_only_the_correct_owner() {
    let (db, store, p, _) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    attach(&db, &store, &p, "s2").await;
    run!(db, store.send(&app(), &body("all"))).unwrap();
    assert_eq!(
        take(&db, &store, "s1").await.unwrap().unwrap()["tings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        take(&db, &store, "s2").await.unwrap().unwrap()["tings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut targeted = body("specific");
    targeted["session_id"] = "s1".into();
    run!(db, store.send(&app(), &targeted)).unwrap();
    assert_eq!(
        take(&db, &store, "s1").await.unwrap().unwrap()["tings"][0]["session_id"],
        "s1"
    );
    assert!(take(&db, &store, "s2").await.unwrap().is_none());
    attach(&db, &store, &principal("bob"), "other").await;
    targeted["key"] = "wrong-owner".into();
    targeted["session_id"] = "other".into();
    assert!(run!(db, store.send(&app(), &targeted)).is_err());
    assert!(take(&db, &store, "other").await.unwrap().is_none());
    targeted["key"] = "gone".into();
    targeted["session_id"] = "missing".into();
    assert!(run!(db, store.send(&app(), &targeted)).is_err());
    run!(db, store.attach_receiver_session("s1", &principal("bob"))).unwrap();
    targeted["key"] = "ambiguous".into();
    targeted["session_id"] = "s1".into();
    targeted.as_object_mut().unwrap().remove("for");
    assert!(run!(db, store.send(&app(), &targeted)).is_err());
    run!(db, store.free_receiver("s2")).unwrap();
    assert_eq!(run!(db, store.receiver_sessions(&p)).unwrap().len(), 1);
}

#[tokio::test]
async fn anonymous_consent_cannot_bypass_attached_identity() {
    let (db, store, p, _) = fixture().await;
    run!(db, store.create_receiver_session("copy", "anon")).unwrap();
    let mut message = body("anon");
    message.as_object_mut().unwrap().remove("for");
    message["session_id"] = "anon".into();
    assert!(run!(db, store.send(&app(), &message)).is_err());
    run!(db, store.register_receiver_apps("anon", &["demo".into()])).unwrap();
    run!(db, store.send(&app(), &message)).unwrap();
    run!(db, store.attach_receiver_session("anon", &p)).unwrap();
    assert!(take(&db, &store, "anon").await.unwrap().is_none());
    assert!(run!(db, store.register_receiver_apps("anon", &["demo".into()])).is_err());
    run!(
        db,
        store.preference(&p, &json!({"app_id":"demo","mode":"blocked"}), false)
    )
    .unwrap();
    message["key"] = "identified".into();
    assert_eq!(
        run!(db, store.send(&app(), &message)).unwrap().1["status"],
        "blocked"
    );
    run!(
        db,
        store.end_session(&p.session, Some("anon"), "session_expired")
    )
    .unwrap();
    message["key"] = "after-logout".into();
    assert!(run!(db, store.send(&app(), &message)).is_err());
}

#[tokio::test]
async fn restrictive_rules_win_and_required_delivery_cannot_bypass_them() {
    let (db, store, p, grant) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    run!(db, store.required_delivery(&p, &grant, Some(true))).unwrap();
    run!(
        db,
        store.preference(&p, &json!({"app_id":"demo","mode":"silent"}), false)
    )
    .unwrap();
    run!(
        db,
        store.preference(
            &p,
            &json!({"app_id":"demo","type":"demo.buildDone","mode":"allowed"}),
            false
        )
    )
    .unwrap();
    let mut message = body("quiet");
    message["delivery"] = "required".into();
    message["from"] = "bob".into();
    assert_eq!(
        run!(db, store.send(&app(), &message)).unwrap().1["mode"],
        "silent"
    );
    assert!(take(&db, &store, "s1").await.unwrap().is_none());
    run!(
        db,
        store.preference(&p, &json!({"from":"bob","mode":"blocked"}), false)
    )
    .unwrap();
    message["key"] = "blocked".into();
    let blocked = run!(db, store.send(&app(), &message)).unwrap().1;
    assert_eq!(blocked["status"], "blocked");
    assert!(
        run!(
            db,
            store.ting("accounts", blocked["id"].as_str().unwrap(), None, None)
        )
        .is_err()
    );
    assert_eq!(run!(db, store.send(&app(), &message)).unwrap().0, 200);
    due(&db, &store, &p, now()).await;
    assert!(take(&db, &store, "s1").await.unwrap().is_none());
}

#[tokio::test]
async fn required_delivery_revocation_suppresses_queued_session_and_hook() {
    let (db, store, p, grant) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    let hook = run!(
        db,
        store.create_hook(&p, "s1", "hook", &json!({"receiver_id":"s1"}))
    )
    .unwrap();
    run!(db, store.required_delivery(&p, &grant, Some(true))).unwrap();
    let mut message = body("required");
    message["delivery"] = "required".into();
    run!(db, store.send(&app(), &message)).unwrap();
    run!(db, store.required_delivery(&p, &grant, Some(false))).unwrap();
    assert!(take(&db, &store, "s1").await.unwrap().is_none());
    assert!(
        run!(db, store.offer("s1", hook["id"].as_str().unwrap()))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn digest_waits_until_next_schedule_after_an_offline_run() {
    let (db, store, p, _) = fixture().await;
    run!(
        db,
        store.preference(&p, &json!({"app_id":"demo","mode":"silent"}), false)
    )
    .unwrap();
    run!(db, store.send(&app(), &body("pending"))).unwrap();
    let at = now();
    due(&db, &store, &p, at).await;
    let next = run!(db, store.silent_schedule(&p)).unwrap()["next_at"]
        .as_i64()
        .unwrap();
    assert!(next > at);
    attach(&db, &store, &p, "s1").await;
    attach(&db, &store, &p, "s2").await;
    store.queue_due_digests(&db, Some(at + 1)).await.unwrap();
    assert!(take(&db, &store, "s1").await.unwrap().is_none());
    store.queue_due_digests(&db, Some(next)).await.unwrap();
    assert_eq!(
        take(&db, &store, "s1").await.unwrap().unwrap()["op"],
        "silent_digest"
    );
    assert_eq!(
        take(&db, &store, "s2").await.unwrap().unwrap()["op"],
        "silent_digest"
    );
    store.queue_due_digests(&db, Some(next + 1)).await.unwrap();
    assert!(take(&db, &store, "s1").await.unwrap().is_none());
}

#[tokio::test]
async fn digest_targeting_disable_and_disconnect_preserve_pending() {
    let (db, store, p, _) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    attach(&db, &store, &p, "s2").await;
    run!(
        db,
        store.preference(&p, &json!({"app_id":"demo","mode":"silent"}), false)
    )
    .unwrap();
    let mut message = body("target");
    message["session_id"] = "s1".into();
    run!(db, store.send(&app(), &message)).unwrap();
    due(&db, &store, &p, now()).await;
    assert!(take(&db, &store, "s2").await.unwrap().is_none());
    run!(db, store.set_silent_schedule(&p, &json!({"enabled":false}))).unwrap();
    assert!(take(&db, &store, "s1").await.unwrap().is_none());
    run!(db, store.set_silent_schedule(&p, &json!({"enabled":true}))).unwrap();
    due(&db, &store, &p, now()).await;
    assert_eq!(
        take(&db, &store, "s1").await.unwrap().unwrap()["op"],
        "silent_digest"
    );
    run!(db, store.send(&app(), &body("untargeted"))).unwrap();
    due(&db, &store, &p, now()).await;
    run!(db, store.free_receiver("s1")).unwrap();
    run!(db, store.free_receiver("s2")).unwrap();
    attach(&db, &store, &p, "s3").await;
    assert!(take(&db, &store, "s3").await.unwrap().is_none());
    due(&db, &store, &p, now() + 86400).await;
    assert_eq!(
        take(&db, &store, "s3").await.unwrap().unwrap()["tings"][0]["key"],
        "untargeted"
    );
}

#[tokio::test]
async fn quieting_a_queued_hook_holds_it_for_digest_and_retains_old_pending_data() {
    let (db, store, p, _) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    let hook = run!(
        db,
        store.create_hook(&p, "s1", "hook", &json!({"receiver_id":"s1"}))
    )
    .unwrap();
    let hid = hook["id"].as_str().unwrap();
    let response = run!(db, store.send(&app(), &body("old"))).unwrap().1;
    let mid = response["id"].as_str().unwrap();
    run!(
        db,
        store.preference(&p, &json!({"app_id":"demo","mode":"silent"}), false)
    )
    .unwrap();
    assert!(take(&db, &store, "s1").await.unwrap().is_none());
    assert!(run!(db, store.offer("s1", hid)).unwrap().is_none());
    change(
        &db,
        "UPDATE tings SET created='2020-01-01T00:00:00.000000Z' WHERE id=$1",
        mid,
    )
    .await;
    assert_eq!(store.prune(&db).await.unwrap(), 0);
    assert!(run!(db, store.ting("accounts", mid, Some("alice"), None)).is_ok());
    due(&db, &store, &p, now()).await;
    assert_eq!(
        take(&db, &store, "s1").await.unwrap().unwrap()["op"],
        "silent_digest"
    );
    assert_eq!(store.prune(&db).await.unwrap(), 0);
    assert!(store.expired_owners(&db).await.unwrap().is_empty());
    assert_eq!(
        run!(db, store.offer("s1", hid)).unwrap().unwrap()["op"],
        "silent_digest"
    );
    assert_eq!(store.prune(&db).await.unwrap(), 0);
    assert!(run!(db, store.ting("accounts", mid, Some("alice"), None)).is_ok());
    run!(db, store.ack("s1", hid, &[mid.into()], "read")).unwrap();
    assert_eq!(store.prune(&db).await.unwrap(), 1);
}

#[tokio::test]
async fn changed_silence_is_visible_and_read_digests_skip_direct_delivery() {
    let (db, store, p, _) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    let hook = run!(
        db,
        store.create_hook(&p, "s1", "hook", &json!({"receiver_id":"s1"}))
    )
    .unwrap();
    let sent = run!(db, store.send(&app(), &body("pending-read")))
        .unwrap()
        .1;
    let mid = sent["id"].as_str().unwrap();
    run!(
        db,
        store.preference(&p, &json!({"app_id":"demo","mode":"silent"}), false)
    )
    .unwrap();
    assert_eq!(
        run!(db, store.ting("accounts", mid, Some("alice"), None)).unwrap()["silent"],
        true
    );
    assert_eq!(
        run!(db, store.tings("accounts", Some("alice"), None, &json!({}))).unwrap()[0]["silent"],
        true
    );
    due(&db, &store, &p, now()).await;
    run!(db, store.read(&p, &[mid.into()])).unwrap();
    assert!(take(&db, &store, "s1").await.unwrap().is_none());
    assert!(
        run!(db, store.offer("s1", hook["id"].as_str().unwrap()))
            .unwrap()
            .is_some()
    );
    assert!(v::filters(&json!({"mode":"muted"})).is_err());
}

#[tokio::test]
async fn digest_hooks_acknowledge_independently_even_after_global_read() {
    let (db, store, p, _) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    let first = run!(
        db,
        store.create_hook(&p, "s1", "first", &json!({"receiver_id":"s1"}))
    )
    .unwrap();
    let second = run!(
        db,
        store.create_hook(&p, "s1", "second", &json!({"receiver_id":"s1"}))
    )
    .unwrap();
    let first = first["id"].as_str().unwrap();
    let second = second["id"].as_str().unwrap();
    run!(
        db,
        store.preference(&p, &json!({"app_id":"demo","mode":"silent"}), false)
    )
    .unwrap();
    let sent = run!(db, store.send(&app(), &body("siblings"))).unwrap().1;
    let mid = sent["id"].as_str().unwrap();
    change(
        &db,
        "UPDATE tings SET created='2020-01-01T00:00:00.000000Z' WHERE id=$1",
        mid,
    )
    .await;
    due(&db, &store, &p, now()).await;
    assert_eq!(
        run!(db, store.offer("s1", first)).unwrap().unwrap()["op"],
        "silent_digest"
    );
    let (_, _, expired) = run!(db, store.ack("s1", first, &[mid.into()], "read")).unwrap();
    assert!(!expired);
    assert_eq!(store.prune(&db).await.unwrap(), 0);
    assert_eq!(
        run!(db, store.ting("accounts", mid, Some("alice"), None)).unwrap()["read"],
        true
    );
    assert_eq!(
        run!(db, store.offer("s1", second)).unwrap().unwrap()["tings"][0]["id"],
        mid
    );
    run!(db, store.ack("s1", second, &[mid.into()], "read")).unwrap();
    assert_eq!(store.prune(&db).await.unwrap(), 1);
}

#[tokio::test]
async fn sender_preferences_paginate_and_filter_without_collisions() {
    let (db, store, p, _) = fixture().await;
    for sender in ["bob", "carol"] {
        run!(
            db,
            store.preference(&p, &json!({"from":sender,"mode":"blocked"}), false)
        )
        .unwrap();
    }
    let filter = json!({"limit":1,"mode":"blocked"});
    let first = run!(
        db,
        store.page(
            run!(db, store.preferences(&p, &filter)).unwrap(),
            "prefs",
            &filter,
            false
        )
    )
    .unwrap();
    let filter = json!({"limit":1,"mode":"blocked","cursor":first["next_cursor"]});
    let second = run!(
        db,
        store.page(
            run!(db, store.preferences(&p, &filter)).unwrap(),
            "prefs",
            &filter,
            false
        )
    )
    .unwrap();
    assert_ne!(first["items"][0]["from"], second["items"][0]["from"]);
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert!(
        run!(db, store.preferences(&p, &json!({"mode":"allowed"})))
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn detected_timezone_defaults_to_midnight_once_and_preserves_manual_settings() {
    let (db, store, p, _) = fixture().await;
    run!(
        db,
        store.initialize_timezone(&p.context, &p.id, "Asia/Kolkata")
    )
    .unwrap();
    let first = run!(db, store.silent_schedule(&p)).unwrap();
    assert_eq!(first["time"], "00:00");
    assert_eq!(first["timezone"], "Asia/Kolkata");
    run!(
        db,
        store.initialize_timezone(&p.context, &p.id, "America/New_York")
    )
    .unwrap();
    assert_eq!(run!(db, store.silent_schedule(&p)).unwrap(), first);
    run!(
        db,
        store.set_silent_schedule(
            &p,
            &json!({"time":"18:45","timezone":"Europe/London","enabled":false})
        )
    )
    .unwrap();
    let custom = run!(db, store.silent_schedule(&p)).unwrap();
    run!(
        db,
        store.initialize_timezone(&p.context, &p.id, "Asia/Kolkata")
    )
    .unwrap();
    assert_eq!(run!(db, store.silent_schedule(&p)).unwrap(), custom);
    let manual = principal("manual");
    run!(
        db,
        store.set_silent_schedule(&manual, &json!({"time":"09:00","timezone":"UTC"}))
    )
    .unwrap();
    run!(
        db,
        store.initialize_timezone(&manual.context, &manual.id, "Asia/Kolkata")
    )
    .unwrap();
    assert_eq!(
        run!(db, store.silent_schedule(&manual)).unwrap()["time"],
        "09:00"
    );
    assert_eq!(
        run!(db, store.silent_schedule(&manual)).unwrap()["timezone"],
        "UTC"
    );
    assert!(
        run!(
            db,
            store.initialize_timezone("accounts", "invalid", "not/a-zone")
        )
        .is_err()
    );
    let schedules: i64 =
        sqlx::query_scalar("SELECT count(*) FROM silent_schedules WHERE recipient='invalid'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(schedules, 0);
}

#[tokio::test]
async fn fallback_timezone_upgrades_once_across_restart() {
    let (db, _) = empty().await;
    let started = || Store::new(&Prefixes::default());
    let p = principal("alice");
    let store = started();
    let fallback = run!(db, store.silent_schedule(&p)).unwrap();
    assert_eq!(fallback["time"], "09:00");
    assert_eq!(fallback["timezone"], "UTC");
    let store = started();
    run!(
        db,
        store.initialize_timezone(&p.context, &p.id, "Asia/Kolkata")
    )
    .unwrap();
    assert_eq!(
        run!(db, store.silent_schedule(&p)).unwrap()["time"],
        "00:00"
    );
    let store = started();
    run!(
        db,
        store.initialize_timezone(&p.context, &p.id, "Europe/London")
    )
    .unwrap();
    assert_eq!(
        run!(db, store.silent_schedule(&p)).unwrap()["timezone"],
        "Asia/Kolkata"
    );
}

#[test]
fn schedule_validation_and_dst_use_local_wall_clock() {
    let after = chrono::DateTime::parse_from_rfc3339("2026-03-08T06:00:00Z")
        .unwrap()
        .timestamp();
    let next = next_schedule("02:30", "America/New_York", after).unwrap();
    assert_eq!(
        chrono::DateTime::from_timestamp(next, 0)
            .unwrap()
            .to_rfc3339(),
        "2026-03-08T07:00:00+00:00"
    );
    let next = next_schedule("09:00", "Asia/Kolkata", after).unwrap();
    assert_eq!(
        chrono::DateTime::from_timestamp(next, 0)
            .unwrap()
            .to_rfc3339(),
        "2026-03-09T03:30:00+00:00"
    );
    assert!(next_schedule("25:00", "UTC", after).is_err());
    assert!(next_schedule("9:00", "UTC", after).is_err());
    assert!(next_schedule("09:00", "not/a-zone", after).is_err());
}

#[tokio::test]
async fn verified_app_registration_respects_configured_prefix_ownership() {
    let prefixes = Prefixes::parse(r#"{"cells":"silicon-cells"}"#).unwrap();
    let db = TestDatabase::new(&prefixes).await;
    let store = Store::new(&prefixes);
    let authority = AppAuthority {
        context: "accounts".into(),
        app_id: "silicon-cells".into(),
        expires_at: now() + 60,
    };
    let body = json!({"type":"cells.databaseFailing","description":"Database failing","schema":{}});
    assert_eq!(
        run!(
            db,
            store.register_app_type(&authority, "silicon-cells", &body)
        )
        .unwrap()
        .0,
        201
    );
    assert_eq!(
        run!(
            db,
            store.register_app_type(&authority, "silicon-cells", &body)
        )
        .unwrap()
        .0,
        200
    );
    let other = AppAuthority {
        app_id: "cells".into(),
        ..authority
    };
    assert!(run!(db, store.register_app_type(&other, "cells", &body)).is_err());
}

#[tokio::test]
async fn verified_app_registration_is_idempotent_and_cannot_cross_apps() {
    let (db, store) = empty().await;
    let authority = AppAuthority {
        context: "accounts".into(),
        app_id: "silicon-organizations".into(),
        expires_at: now() + 60,
    };
    let body = json!({"type":"silicon-organizations.roleChanged","description":"Organization role changed","schema":{}});
    assert_eq!(
        run!(
            db,
            store.register_app_type(&authority, "silicon-organizations", &body)
        )
        .unwrap()
        .0,
        201
    );
    assert_eq!(
        run!(
            db,
            store.register_app_type(&authority, "silicon-organizations", &body)
        )
        .unwrap()
        .0,
        200
    );
    assert!(
        run!(
            db,
            store.register_app_type(
                &authority,
                "write",
                &json!({"type":"write.documentChanged","description":"Other app","schema":{}})
            )
        )
        .is_err()
    );
    assert!(
        run!(
            db,
            store.register_app_type(
                &authority,
                "silicon-organizations",
                &json!({"type":"write.documentChanged","description":"Other app","schema":{}})
            )
        )
        .is_err()
    );
    assert!(run!(db, store.register_app_type(&authority, "silicon-organizations", &json!({"type":"silicon-organizations.roleChanged","description":"Different description","schema":{}}))).is_err());
}

#[tokio::test]
async fn many_tings_get_separate_answers_and_keep_their_order() {
    let (db, store, p, _) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    // Data that was moved here can have a subscription without this row.
    change(&db, "DELETE FROM recipients WHERE recipient=$1", "alice").await;
    let mut wrong = body("wrong");
    wrong["data"]["n"] = "one".into();
    let mut stranger = body("stranger");
    stranger["for"] = "bob".into();
    let mut changed = body("first");
    changed["data"]["n"] = 2.into();
    let mut lost = body("lost");
    lost.as_object_mut().unwrap().remove("for");
    lost["session_id"] = "gone".into();
    let tings = [
        body("first"),
        wrong,
        stranger,
        body("second"),
        body("first"),
        changed,
        lost,
        json!({"type":"demo.buildDone"}),
        body("third"),
    ];
    let answers = run!(db, store.send_many(&app(), &tings)).unwrap();
    let status = |answer: &Result<(u16, Value)>| match answer {
        Ok((status, _)) => *status,
        Err(error) => error.status,
    };
    let found: Vec<u16> = answers.iter().map(status).collect();
    assert_eq!(found, [202, 400, 403, 202, 200, 409, 409, 400, 202]);
    let ting = |n: usize| answers[n].as_ref().unwrap().1.clone();
    assert_eq!(ting(0), ting(4));
    let got = take(&db, &store, "s1").await.unwrap().unwrap();
    let got: Vec<_> = got["tings"].as_array().unwrap().iter().collect();
    assert_eq!(got.len(), 3);
    for (n, sent) in [0, 3, 8].into_iter().enumerate() {
        assert_eq!(got[n]["id"], ting(sent)["id"]);
        assert_eq!(got[n]["created_at"], ting(sent)["created_at"]);
    }
    // Somebody who was refused leaves nothing behind.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM recipients WHERE recipient='bob'")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(
        run!(db, store.send(&app(), &body("second"))).unwrap(),
        (200, ting(3))
    );
}

#[tokio::test]
async fn first_tings_at_the_same_moment_all_arrive() {
    let (db, store, p, _) = fixture().await;
    for round in 0..10 {
        // As after the move of somebody who subscribed and never got a ting.
        change(&db, "DELETE FROM recipients WHERE recipient=$1", "alice").await;
        let send = |n: usize| {
            let (db, store) = (&db, &store);
            async move { run!(db, store.send(&app(), &body(&format!("{round}-{n}")))) }
        };
        let (a, b, c) = tokio::join!(send(1), send(2), send(3));
        for sent in [a, b, c] {
            assert_eq!(sent.unwrap().0, 202);
        }
    }
    assert_eq!(
        run!(db, store.tings("accounts", Some(&p.id), None, &json!({})))
            .unwrap()
            .len(),
        30
    );
}

#[tokio::test]
async fn a_broken_schema_refuses_only_its_own_tings() {
    let (db, store, p, _) = fixture().await;
    run!(
        db,
        store.register_type(
            &p,
            "demo",
            &json!({"type":"demo.other","description":"Other","schema":{}}),
            None
        )
    )
    .unwrap();
    let broken = "UPDATE type_schemas SET schema='{\"type\":7}' WHERE name=$1";
    change(&db, broken, "demo.other").await;
    let mut other = body("other");
    other["type"] = "demo.other".into();
    let tings = [body("one"), other, body("two")];
    let answers = run!(db, store.send_many(&app(), &tings)).unwrap();
    let good: Vec<bool> = answers.iter().map(Result::is_ok).collect();
    assert_eq!(good, [true, false, true]);
}

#[tokio::test]
async fn many_silent_tings_give_each_person_one_schedule() {
    let (db, store, _, _) = fixture().await;
    let mut tings = vec![];
    for n in 0..5 {
        let proof = Proof {
            context: "accounts".into(),
            app_id: "demo".into(),
            actor_id: format!("person-{n}"),
            expires_at: now() + 3600,
        };
        run!(db, store.subscribe_app(&proof, &json!({"app_id":"demo"}))).unwrap();
        run!(
            db,
            store.preference(
                &principal(&proof.actor_id),
                &json!({"app_id":"demo","mode":"silent"}),
                false
            )
        )
        .unwrap();
        for key in 0..2 {
            let mut ting = body(&format!("{n}-{key}"));
            ting["for"] = proof.actor_id.clone().into();
            tings.push(ting);
        }
    }
    sqlx::query("DELETE FROM silent_schedules")
        .execute(db.pool())
        .await
        .unwrap();
    for answer in run!(db, store.send_many(&app(), &tings)).unwrap() {
        assert_eq!(answer.unwrap().1["silent"], true);
    }
    let found: i64 = sqlx::query_scalar("SELECT count(*) FROM silent_schedules")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(found, 5);
}

#[tokio::test]
async fn a_later_ting_waits_until_the_earlier_one_is_stored() {
    let (db, store, _, _) = fixture().await;
    let mut slow = db.begin().await.unwrap();
    let earlier = store.send(&mut slow, &app(), &body("earlier")).await;
    let earlier = earlier.unwrap().1;
    let later = async { run!(db, store.send(&app(), &body("later"))) };
    tokio::pin!(later);
    let wait = std::time::Duration::from_millis(500);
    assert!(tokio::time::timeout(wait, &mut later).await.is_err());
    slow.commit().await.unwrap();
    let later = later.await.unwrap().1;
    assert!(earlier["created_at"].as_str() < later["created_at"].as_str());
}

#[tokio::test]
async fn the_same_people_in_another_order_never_block_each_other() {
    let (db, store, _, _) = fixture().await;
    let people: Vec<String> = (0..20).map(|n| format!("person-{n}")).collect();
    for person in &people {
        let proof = Proof {
            context: "accounts".into(),
            app_id: "demo".into(),
            actor_id: person.clone(),
            expires_at: now() + 3600,
        };
        run!(db, store.subscribe_app(&proof, &json!({"app_id":"demo"}))).unwrap();
    }
    let tings = |name: String, backwards: bool| {
        let mut tings: Vec<Value> = people
            .iter()
            .map(|person| {
                let mut ting = body(&format!("{name}-{person}"));
                ting["for"] = person.clone().into();
                ting
            })
            .collect();
        if backwards {
            tings.reverse();
        }
        tings
    };
    // Without the retry that a deadlock would get.
    let send = |tings: Vec<Value>| {
        let (db, store) = (&db, &store);
        async move {
            let mut tx = db.begin().await.unwrap();
            let answers = store.send_many(&mut tx, &app(), &tings).await.unwrap();
            tx.commit().await.unwrap();
            assert!(answers.iter().all(Result::is_ok));
        }
    };
    for round in 0..20 {
        tokio::join!(
            send(tings(format!("{round}-a"), false)),
            send(tings(format!("{round}-b"), true)),
            send(tings(format!("{round}-c"), false))
        );
    }
}

#[tokio::test]
async fn a_digest_written_to_a_lost_connection_stays_open() {
    let (db, store, p, _) = fixture().await;
    attach(&db, &store, &p, "s1").await;
    let quiet = json!({"app_id":"demo","mode":"silent"});
    run!(db, store.preference(&p, &quiet, false)).unwrap();
    run!(db, store.send(&app(), &body("quiet"))).unwrap();
    due(&db, &store, &p, now()).await;
    let digest = run!(db, store.offer_session("s1")).unwrap().unwrap();
    // Another copy gave the connection up before this one could say that it was written.
    run!(db, store.free_receiver("s1")).unwrap();
    run!(db, store.written("s1", &digest.written)).unwrap();
    let sent: bool = sqlx::query_scalar("SELECT sent FROM silent_state")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(!sent);
}

#[tokio::test]
async fn an_app_cannot_undo_the_off_of_its_recipient() {
    let (db, store, p, sid) = fixture().await;
    let proof = Proof {
        context: p.context.clone(),
        app_id: "demo".into(),
        actor_id: p.id.clone(),
        expires_at: now() + 3600,
    };
    let app_id = json!({"app_id":"demo"});
    // The app ends it: then it can start it again.
    run!(db, store.revoke("accounts", &sid, None, Some("demo"))).unwrap();
    let refused = run!(db, store.send(&app(), &body("ended"))).unwrap_err();
    assert_eq!(refused.body["error"]["code"], "recipient_not_registered");
    let again = run!(db, store.subscribe_app(&proof, &app_id)).unwrap();
    assert_eq!((again.0, &again.1["active"]), (201, &json!(true)));
    // Alice switches it off: then only she can.
    run!(db, store.revoke("accounts", &sid, Some(&p.id), None)).unwrap();
    run!(db, store.revoke("accounts", &sid, None, Some("demo"))).unwrap();
    let again = run!(db, store.subscribe_app(&proof, &app_id)).unwrap();
    assert_eq!((again.0, &again.1["active"]), (200, &json!(false)));
    // Apps already know this answer, and do not try again.
    change(&db, "DELETE FROM recipients WHERE recipient=$1", "alice").await;
    let off = run!(db, store.send(&app(), &body("off"))).unwrap();
    assert_eq!((off.0, &off.1["status"]), (202, &json!("blocked")));
    assert!(run!(db, store.allow(&principal("bob"), &sid)).is_err());
    run!(db, store.allow(&p, &sid)).unwrap();
    assert_eq!(run!(db, store.send(&app(), &body("on"))).unwrap().0, 202);
}
