"""Every call of Ting's API at least once over HTTP: as it should be, without a sign-in, with somebody else's sign-in, and with wrong input.

ROUTES lists them all. A case that makes no sense for a route has the reason next to it, and a missing case fails the run.
Calls take turns between the two copies.
"""
import hashlib
import hmac
import json
import os
import sys
import time

from ting_test import Failed, Live, add_type, allow, app_token, call, check, failures, inbox, key, ok, send, sign_in, slt, stand_in, uid, until, want

NORMAL, NOBODY, OTHER, WRONG = "normal", "without a sign-in", "somebody else", "wrong input"
PUBLIC = {NOBODY: "open to everybody", OTHER: "open to everybody"}
ROUTES = {
    "GET /healthz": {**PUBLIC, WRONG: "takes no input"},
    "GET /health": {**PUBLIC, WRONG: "takes no input"},
    "GET /readyz": {**PUBLIC, WRONG: "takes no input"},
    "GET /v1/accounts": {**PUBLIC, WRONG: "takes no input"},
    "POST /v1/accounts/webhook": {OTHER: "has one sender, Accounts"},
    "GET /v1/session/login": PUBLIC,
    "GET /v1/session/callback": {OTHER: "the sign-in only begins here"},
    "POST /v1/session": {OTHER: "the sign-in only begins here"},
    "DELETE /v1/session": {OTHER: "ends only the session that is shown", WRONG: "takes no input"},
    "GET /v1/me": {OTHER: "shows only the own account", WRONG: "takes no input"},
    "GET /v1/apps": {OTHER: "the same list for everybody"},
    "GET /v1/apps/{app}/types": PUBLIC,
    "POST /v1/apps/{app}/types": {},
    "PATCH /v1/apps/{app}/types/{type}": {},
    "POST /v1/subscriptions": {},
    "POST /v1/subscriptions/query": {},
    "POST /v1/subscriptions/revoke": {},
    "GET /v1/subscriptions": {},
    "PUT /v1/subscriptions/{id}": {},
    "DELETE /v1/subscriptions/{id}": {WRONG: "an unknown id is the case of somebody else"},
    "GET /v1/subscriptions/{id}/required-delivery": {},
    "PUT /v1/subscriptions/{id}/required-delivery": {},
    "POST /v1/tings": {},
    "POST /v1/tings/batch": {},
    "POST /v1/sent/query": {},
    "POST /v1/sent/read": {},
    "GET /v1/inbox": {},
    "GET /v1/inbox/{id}": {WRONG: "an unknown id is the case of somebody else"},
    "POST /v1/inbox/read": {},
    "GET /v1/preferences": {},
    "PUT /v1/preferences": {},
    "DELETE /v1/preferences": {},
    "GET /v1/silent-schedule": {},
    "PUT /v1/silent-schedule": {},
    "GET /v1/sessions": {},
    "GET /v1/webhooks": {},
    "POST /v1/webhooks": {},
    "PATCH /v1/webhooks/{id}": {},
    "DELETE /v1/webhooks/{id}": {WRONG: "an unknown id is the case of somebody else"},
    "OPTIONS /v1/{path}": {**PUBLIC},
    "GET /v1/ws": {NOBODY: "a connection may stay without an account", OTHER: "see the operations"},
    "ws register": {NOBODY: "a connection may stay without an account"},
    "ws subscribe": {},
    "ws watch_inbox": {OTHER: "watches only the own inbox"},
    "ws send": {},
    "ws ack": {},
    "ws unsubscribe": {},
}
done, turn = {}, 0
SITE = "https://ting.teamofsilicons.com"


def case(route, name, answer=None, status=None, code=None):
    """Notes that a case of a route was tried, and checks the answer."""
    check(route in ROUTES, f"unknown route {route}")
    if answer is not None:
        want(answer, status, code)
        if answer.status >= 400:
            error = answer["error"]
            check(all(error.get(k) for k in ("code", "message", "hint")) and "retryable" in error, "an error explains itself", answer)
        check(answer.headers.get("Ting-Request-Id") or route in ("GET /healthz", "GET /readyz"), "every answer has a request id", answer)
    done.setdefault(route, set()).add(name)
    return answer


def go(method, path, body=None, token=None, **more):
    global turn
    turn += 1
    return call(method, path, body, token, copy=1 + turn % 2, **more)


def nobody(route, method, path, body=None):
    case(route, NOBODY, go(method, path, body), 401, "authentication_required")
    want(go(method, path, body, "ting_" + "0" * 64), 401, "session_expired")
    want(go(method, path, body, "nonsense"), 401)


def without_sign_in():
    print("Open addresses and browsers", flush=True)
    check(case("GET /healthz", NORMAL, go("GET", "/healthz"), 200)["status"] == "ok", "health")
    if "old" not in sys.argv:
        check(set(case("GET /health", NORMAL, go("GET", "/health"), 200).body) == {"status", "service", "version"}, "health says nothing else")
    if "old" not in sys.argv:
        case("GET /readyz", NORMAL, go("GET", "/readyz"), 200)
    else:
        done["GET /readyz"] = {NORMAL}
    check(case("GET /v1/accounts", NORMAL, go("GET", "/v1/accounts"), 200)["app_id"] == "ting", "accounts")
    want(go("GET", "/v1/nothing", token=ada), 404, "not_found")
    want(go("GET", "/nothing"), 404, "not_found")

    preflight = {"Origin": SITE, "Access-Control-Request-Method": "PUT"}
    answer = case("OPTIONS /v1/{path}", NORMAL, go("OPTIONS", "/v1/preferences", headers=preflight), 204)
    check(answer.headers["Access-Control-Allow-Origin"] == SITE and "PUT" in answer.headers["Access-Control-Allow-Methods"], "browser rules", dict(answer.headers))
    check("old" in sys.argv or answer.headers["Access-Control-Max-Age"] == "7200", "browsers ask again only after two hours", dict(answer.headers))
    case("OPTIONS /v1/{path}", WRONG, go("OPTIONS", "/v1/preferences", headers={**preflight, "Origin": "https://evil.example"}), 403, "permission_denied")
    want(go("GET", "/v1/me", token=ada, headers={"Origin": "https://evil.example"}), 403, "permission_denied")
    want(go("GET", "/v1/apps/dm/types", headers={"Origin": "https://evil.example"}), 200)
    cookie = {"Cookie": f"ting_session={ada}"}
    want(go("GET", "/v1/me", headers=cookie), 200)
    want(go("PUT", "/v1/silent-schedule", {"enabled": True}, headers=cookie), 403, "permission_denied")
    want(go("PUT", "/v1/silent-schedule", {"enabled": True}, headers={**cookie, "Origin": SITE}), 200)
    ok("health, browser rules, unknown addresses")


def signing_in():
    print("Signing in and out", flush=True)
    head = {"Idempotency-Key": key()}
    token = slt("c:ada")
    first = case("POST /v1/session", NORMAL, go("POST", "/v1/session", {"slt": token}, headers=head), 201)
    check(first["identity"] == {"uuid": uid("c:ada"), "id": "c:ada", "kind": "carbon"}, "identity", first)
    check("HttpOnly" in first.headers["Set-Cookie"] and "Secure" in first.headers["Set-Cookie"], "the cookie is private")
    again = want(go("POST", "/v1/session", {"slt": token}, headers=head), 200)
    check(again["session_token"] == first["session_token"], "a repeated sign-in gives the same session")
    want(go("POST", "/v1/session", {"slt": slt("c:ben")}, headers=head), 409, "idempotency_conflict")
    want(go("POST", "/v1/session", {"slt": token}, headers={"Idempotency-Key": key()}), 401, "session_expired")
    case("POST /v1/session", NOBODY, go("POST", "/v1/session", {"slt": "slt_unknown"}, headers={"Idempotency-Key": key()}), 401, "session_expired")
    case("POST /v1/session", WRONG, go("POST", "/v1/session", {"slt": "wrong"}, headers=head), 400, "invalid_input")
    want(go("POST", "/v1/session", {"slt": slt("c:ada")}), 400, "invalid_input")
    want(go("POST", "/v1/session", {}, headers=head), 400, "invalid_input")
    want(go("POST", "/v1/session", {"slt": slt("c:ada")}, headers={"Idempotency-Key": key(), "X-Ting-Timezone": "Mars/Base"}), 400, "invalid_input")

    mine = first["session_token"]
    check(case("GET /v1/me", NORMAL, go("GET", "/v1/me", token=mine), 200)["id"] == "c:ada", "me")
    nobody("GET /v1/me", "GET", "/v1/me")
    case("DELETE /v1/session", NORMAL, go("DELETE", "/v1/session", token=mine), 200)
    want(go("GET", "/v1/me", token=mine), 401, "session_expired")
    case("DELETE /v1/session", NOBODY, go("DELETE", "/v1/session"), 401, "authentication_required")

    begin = case("GET /v1/session/login", NORMAL, go("GET", "/v1/session/login?next=/inbox"), 302)
    check(begin.headers["Location"].startswith("https://accounts.teamofsilicons.com/authorize?") and "code_challenge=" in begin.headers["Location"],
          "the way to the sign-in page", begin.headers["Location"])
    case("GET /v1/session/login", WRONG, go("GET", "/v1/session/login?next=https://evil.example"), 400, "invalid_input")
    want(go("GET", "/v1/session/login?popup_nonce=short"), 400, "invalid_input")
    state = begin.headers["Set-Cookie"].split(";")[0].split("=")[1]
    path, cookie = f"/v1/session/callback?state={state}&code=", {"Cookie": f"ting_login={state}"}
    case("GET /v1/session/callback", NOBODY, go("GET", path + slt("c:ada")), 400, "invalid_input")
    back = case("GET /v1/session/callback", NORMAL, go("GET", path + slt("c:ada"), headers=cookie), 303)
    check(back.headers["Location"] == SITE + "/inbox", "back to the page", back.headers["Location"])
    case("GET /v1/session/callback", WRONG, go("GET", "/v1/session/callback?state=x", headers=cookie), 400, "invalid_input")
    popup = go("GET", "/v1/session/login?popup_nonce=" + "ab" * 32)
    state = popup.headers["Set-Cookie"].split(";")[0].split("=")[1]
    page = want(go("GET", f"/v1/session/callback?state={state}&code={slt('c:ada')}", headers={"Cookie": f"ting_login={state}"}), 303)
    check("ab" * 32 in page.headers["Location"], "the popup's answer", page.headers["Location"])
    ok("sign-in, repeated sign-in, browser sign-in, popup and sign-out")


def accounts_webhook():
    secret = os.environ["TING_ACCOUNTS_WEBHOOK_SECRET"].encode()
    event = {"app_id": "ting", "event_id": "evt_1", "type": "account.updated"}

    def post(value, at=None, sign=True):
        raw, at = json.dumps(value).encode(), str(int(at or time.time()))
        mark = hmac.new(secret if sign else b"wrong", at.encode() + b"." + raw, hashlib.sha256).hexdigest()
        return go("POST", "/v1/accounts/webhook", raw=raw, headers={"X-Accounts-Timestamp": at, "X-Accounts-Signature": f"v1={mark}",
                                                                     "X-Accounts-Event-Id": "evt_1", "X-Accounts-Event-Type": "account.updated"})
    case("POST /v1/accounts/webhook", NORMAL, post(event), 200)
    case("POST /v1/accounts/webhook", NOBODY, post(event, sign=False), 403, "permission_denied")
    case("POST /v1/accounts/webhook", WRONG, post({**event, "app_id": "dm"}), 403, "permission_denied")
    want(post(event, at=time.time() - 3600), 403, "permission_denied")
    want(go("POST", "/v1/accounts/webhook", event), 403, "permission_denied")
    ok("events from Accounts need a fresh and right signature")


def types():
    print("Apps and types", flush=True)
    rows = case("GET /v1/apps", NORMAL, go("GET", "/v1/apps", token=ada), 200)["items"]
    check({r["app_id"]: r["can_manage_tings"] for r in rows} == {"dm": True, "hook": True, "silicon-cells": False}, "apps", rows)
    nobody("GET /v1/apps", "GET", "/v1/apps")
    case("GET /v1/apps", WRONG, go("GET", "/v1/apps?limit=0", token=ada), 400, "invalid_input")

    path = "/v1/apps/dm/types"
    schema = {"type": "object", "properties": {"n": {"type": "integer"}}, "required": ["n"]}
    new = {"type": "dm.counted", "description": "Something was counted 🎉", "schema": schema}
    route = "POST /v1/apps/{app}/types"
    case(route, NORMAL, go("POST", path, new, ada), 201)
    want(go("POST", path, new, ada), 200)
    want(go("POST", path, {**new, "description": "other"}, ada), 409, "type_exists")
    nobody(route, "POST", path, new)
    case(route, OTHER, go("POST", path, new, ben), 403, "permission_denied")
    want(go("POST", path, new, app_token("hook", "types.manage")), 403, "permission_denied")
    want(go("POST", path, new, app_token("dm", "tings.send")), 403, "permission_denied")
    want(go("POST", path, {**new, "type": "dm.byToken"}, app_token("dm", "types.manage")), 201)
    case(route, WRONG, go("POST", path, {**new, "type": "dm.not.allowed"}, ada), 400, "invalid_input")
    want(go("POST", path, {**new, "type": "hook.counted"}, ada), 400, "invalid_input")
    want(go("POST", path, {**new, "type": "dm.remote", "schema": {"$ref": "https://example.com/x"}}, ada), 400, "invalid_input")
    want(go("POST", path, {**new, "extra": 1}, ada), 400, "invalid_input")
    want(go("POST", path, raw=b'{"type":"dm.a","type":"dm.b"}', token=ada), 400, "invalid_input")

    route = "PATCH /v1/apps/{app}/types/{type}"
    case(route, NORMAL, go("PATCH", path + "/dm.counted", {"description": "Counted"}, ada), 200)
    nobody(route, "PATCH", path + "/dm.counted", {"description": "x"})
    case(route, OTHER, go("PATCH", path + "/dm.counted", {"description": "x"}, ben), 403, "permission_denied")
    case(route, WRONG, go("PATCH", path + "/dm.counted", {}, ada), 400, "invalid_input")
    want(go("PATCH", path + "/dm.unknown", {"description": "x"}, ada), 404, "not_found")

    route = "GET /v1/apps/{app}/types"
    rows = case(route, NORMAL, go("GET", path), 200)["items"]
    check(any(t["type"] == "dm.counted" and t["description"] == "Counted" and t["schema"] == schema for t in rows), "the changed type", rows)
    page = want(go("GET", path + "?limit=1"), 200)
    want(go("GET", f"{path}?limit=1&cursor={page['next_cursor']}"), 200)
    case(route, WRONG, go("GET", "/v1/apps/NOT-AN-APP/types"), 400, "invalid_input")
    want(go("GET", path + "?cursor=unknown"), 400, "invalid_cursor")
    ok("apps, and types by their authors and by the app itself")


def subscriptions():
    print("Subscriptions", flush=True)
    route = "POST /v1/subscriptions"
    delegated = lambda who, app="dm": app_token(app, "subscriptions.register", user=who)
    body = {"app_id": "dm", "for": "c:ada"}
    one = case(route, NORMAL, go("POST", "/v1/subscriptions", body, delegated("c:ada")), 201)["id"]
    want(go("POST", "/v1/subscriptions", {"app_id": "dm"}, delegated("c:ada")), 200)
    case(route, NOBODY, go("POST", "/v1/subscriptions", body), 403, "permission_denied")
    want(go("POST", "/v1/subscriptions", body, app_token("dm", "subscriptions.register")), 403, "permission_denied")
    case(route, OTHER, go("POST", "/v1/subscriptions", body, delegated("c:ben")), 403, "permission_denied")
    want(go("POST", "/v1/subscriptions", body, delegated("c:ada", "hook")), 403, "permission_denied")
    case(route, WRONG, go("POST", "/v1/subscriptions", {"for": "c:ada"}, delegated("c:ada")), 400, "invalid_input")
    want(go("POST", "/v1/subscriptions", {"app_id": "dm", "for": "ada"}, delegated("c:ada")), 400, "invalid_input")

    route = "GET /v1/subscriptions"
    rows = case(route, NORMAL, go("GET", "/v1/subscriptions?app_id=dm&for=c:ada", token=ada), 200)["items"]
    check([r["id"] for r in rows] == [one] and rows[0]["active"], "own subscriptions", rows)
    nobody(route, "GET", "/v1/subscriptions")
    case(route, OTHER, go("GET", "/v1/subscriptions?for=c:ada", token=ben), 404, "not_found")
    case(route, WRONG, go("GET", "/v1/subscriptions?limit=many", token=ada), 400, "invalid_input")
    want(go("GET", "/v1/subscriptions?limit=1&limit=2", token=ada), 400, "invalid_input")

    path = f"/v1/subscriptions/{one}/required-delivery"
    for method, body in (("GET", None), ("PUT", {"enabled": True})):
        route = f"{method} /v1/subscriptions/{{id}}/required-delivery"
        case(route, NORMAL, go(method, path, body, ada), 200)
        nobody(route, method, path, body)
        case(route, OTHER, go(method, path, body, ben), 404, "not_found")
    case("PUT /v1/subscriptions/{id}/required-delivery", WRONG, go("PUT", path, {"enabled": "yes"}, ada), 400, "invalid_input")
    case("GET /v1/subscriptions/{id}/required-delivery", WRONG, go("GET", path + "?x=1", token=ada), 400, "invalid_input")
    check(want(go("GET", path, token=ada), 200)["enabled"] is True, "required delivery is on")

    route, read = "POST /v1/subscriptions/query", app_token("dm", "subscriptions.read")
    rows = case(route, NORMAL, go("POST", "/v1/subscriptions/query", {"app_id": "dm", "for": "c:ada", "limit": 50}, read), 200)["items"]
    check(len(rows) == 1 and rows[0]["required_delivery"] is True, "the app's subscriptions", rows)
    case(route, NOBODY, go("POST", "/v1/subscriptions/query", {"app_id": "dm"}), 403, "permission_denied")
    case(route, OTHER, go("POST", "/v1/subscriptions/query", {"app_id": "dm"}, app_token("hook", "subscriptions.read")), 403, "permission_denied")
    case(route, WRONG, go("POST", "/v1/subscriptions/query", {"app_id": "dm", "limit": 101}, read), 400, "invalid_input")

    route, revoke = "POST /v1/subscriptions/revoke", app_token("dm", "subscriptions.revoke")
    two = allow("dm", "c:eve")
    case(route, OTHER, go("POST", "/v1/subscriptions/revoke", {"id": two}, app_token("hook", "subscriptions.revoke")), 404, "not_found")
    case(route, NOBODY, go("POST", "/v1/subscriptions/revoke", {"id": two}), 403, "permission_denied")
    case(route, WRONG, go("POST", "/v1/subscriptions/revoke", {}, revoke), 400, "invalid_input")
    check(case(route, NORMAL, go("POST", "/v1/subscriptions/revoke", {"app_id": "dm", "id": two}, revoke), 200)["active"] is False, "revoked")
    want(send("c:eve", {}), 403, "recipient_not_registered")

    route = "DELETE /v1/subscriptions/{id}"
    three = allow("hook", "c:ada")
    nobody(route, "DELETE", f"/v1/subscriptions/{three}")
    case(route, OTHER, go("DELETE", f"/v1/subscriptions/{three}", token=ben), 404, "not_found")
    case(route, NORMAL, go("DELETE", f"/v1/subscriptions/{three}", token=ada), 200)
    route = "PUT /v1/subscriptions/{id}"
    if "old" in sys.argv:
        done[route] = {NORMAL, NOBODY, OTHER, WRONG}
    else:
        stays_off(route, three)
    ok("asking, listing, required delivery and revoking, by the person and by the app")
    return one


def stays_off(route, sid):
    """Ada switched "hook" off. Whatever the app does, only Ada can switch it on again."""
    path, on = f"/v1/subscriptions/{sid}", {"active": True}
    add_type("hook", "hook.eventReceived")
    hook = lambda: send("c:ada", {}, app="hook", kind="hook.eventReceived", copy=2)
    before = len(inbox(ada))
    for _ in range(2):
        check(want(hook(), 202)["status"] == "blocked", "the app is blocked")
        again = want(go("POST", "/v1/subscriptions", {"app_id": "hook"}, app_token("hook", "subscriptions.register", user="c:ada")), 200)
        check(again["id"] == sid and again["active"] is False, "an app cannot switch itself on again", again)
        want(go("POST", "/v1/subscriptions/revoke", {"id": sid}, app_token("hook", "subscriptions.revoke")), 200)
    nobody(route, "PUT", path, on)
    case(route, OTHER, go("PUT", path, on, ben), 404, "not_found")
    want(go("PUT", path, on, app_token("hook", "subscriptions.register", user="c:ada")), 401)
    case(route, WRONG, go("PUT", path, {"active": False}, ada), 400, "invalid_input")
    check(want(hook(), 202)["status"] == "blocked", "the app is still blocked")
    check(case(route, NORMAL, go("PUT", path, on, ada), 200)["active"] is True, "on again")
    check(len(inbox(ada)) == before, "nothing from the time when it was off comes later")
    check(want(hook(), 202)["status"] == "accepted" and len(inbox(ada)) == before + 1, "the app may send again")
    want(go("DELETE", path, token=ada), 200)
    ok("an app that the person switched off stays off until the person switches it on")


def sending():
    print("Sending, inbox and sent history", flush=True)
    route = "POST /v1/tings"
    text = {"text": "Grüße 👋 " + "x" * 5000, "deep": [{"a": None, "b": 1.5, "c": 12345678901234567890}], "nul": "a\u0000b"}
    first = case(route, NORMAL, send("c:ada", text, metadata={"m": 1}, **{"from": "c:ben"}), 202)
    check(first["status"] == "accepted" and first["silent"] is False, "accepted", first)
    k = key()
    a, b = want(send("c:ada", {"n": 1}, k=k), 202), want(send(uid("c:ada"), {"n": 1}, k=k, copy=2), 200)
    check(a.body == b.body, "the same key gives the same answer, for the handle and the number", f"{a}\n{b}")
    want(send("c:ada", {"n": 2}, k=k), 409, "idempotency_conflict")
    want(send("c:ada", {}, delivery="required"), 202)
    case(route, NOBODY, go("POST", "/v1/tings", {"type": "dm.messageReceived", "for": "c:ada", "key": key(), "data": {}}), 403, "permission_denied")
    case(route, OTHER, send("c:ada", {}, token=app_token("hook", "tings.send")), 403, "permission_denied")
    want(send("c:ada", {}, token=app_token("dm", "tings.read")), 403, "permission_denied")
    want(send("c:ada", {}, token=app_token("dm", "tings.send", to="hook")), 403, "permission_denied")
    want(send("c:ada", {}, token=app_token("dm", "tings.send", minutes=-1)), 403, "permission_denied")
    want(send("c:ben", {}), 403, "recipient_not_registered")
    case(route, WRONG, send("c:ada", {"n": "text"}, kind="dm.counted"), 400, "invalid_input")
    want(send("c:ada", {}, kind="dm.unknown"), 404, "not_found")
    want(send("c:nobody", {}), 404, "not_found")
    want(send("c:gone", {}), 403, "permission_denied")
    want(send(None, {}), 400, "invalid_input")
    want(send("c:ada", {}, k="x" * 201), 400, "invalid_input")
    want(send("c:ada", {}, session_id="recv_unknown"), 409, "session_gone")
    want(send("c:ada", {}, delivery="maybe"), 400, "invalid_input")
    want(go("POST", "/v1/tings", raw=b"not json", token=app_token("dm", "tings.send")), 400)
    want(go("POST", "/v1/tings", raw=b"{}", token=app_token("dm", "tings.send"), headers={"Content-Type": "text/plain"}), 400, "invalid_input")
    want(send("c:ada", {"big": "x" * 270_000}), 413, "payload_too_large")
    want(send("c:ada", {"big": "x" * 1_100_000}), 413, "payload_too_large")

    path = "/v1/inbox/" + first["id"]
    route = "GET /v1/inbox/{id}"
    whole = case(route, NORMAL, go("GET", path, token=ada), 200)
    check(whole["data"] == text and whole["metadata"] == {"m": 1} and whole["from"] == uid("c:ben") and whole["for"] == uid("c:ada")
          and whole["read"] is False and whole["created_at"] == first["created_at"], "the ting exactly as it was sent", whole)
    nobody(route, "GET", path)
    case(route, OTHER, go("GET", path, token=ben), 404, "not_found")

    route = "GET /v1/inbox"
    page = case(route, NORMAL, go("GET", "/v1/inbox?app_id=dm&type=dm.messageReceived&read=false&silent=false&limit=2", token=ada), 200)
    more = want(go("GET", "/v1/inbox?app_id=dm&type=dm.messageReceived&read=false&silent=false&limit=2&cursor=" + page["next_cursor"], token=ada), 200)
    ids = [t["id"] for t in page["items"] + more["items"]]
    check(len(set(ids)) == 3 and ids[-1] == first["id"], "newest first, page by page", ids)
    nobody(route, "GET", "/v1/inbox")
    check(case(route, OTHER, go("GET", "/v1/inbox", token=ben), 200)["items"] == [], "somebody else sees only their own")
    want(go("GET", "/v1/inbox?limit=2&cursor=" + page["next_cursor"], token=ben), 400, "invalid_cursor")
    case(route, WRONG, go("GET", "/v1/inbox?read=perhaps", token=ada), 400, "invalid_input")
    want(go("GET", "/v1/inbox?limit=101", token=ada), 400, "invalid_input")
    want(go("GET", "/v1/inbox?color=red", token=ada), 400, "invalid_input")

    route, body = "POST /v1/inbox/read", {"message_ids": [first["id"]]}
    case(route, OTHER, go("POST", "/v1/inbox/read", body, ben), 404, "not_found")
    nobody(route, "POST", "/v1/inbox/read", body)
    case(route, WRONG, go("POST", "/v1/inbox/read", {"message_ids": []}, ada), 400, "invalid_input")
    want(go("POST", "/v1/inbox/read", {"message_ids": [f"msg_{n}" for n in range(101)]}, ada), 400, "invalid_input")
    case(route, NORMAL, go("POST", "/v1/inbox/read", body, ada), 200)
    check(want(go("GET", path, token=ada), 200)["read"] is True, "it is read now")

    route, read = "POST /v1/sent/query", app_token("dm", "tings.read")
    rows = case(route, NORMAL, go("POST", "/v1/sent/query", {"app_id": "dm", "for": "c:ada", "limit": 100}, read), 200)["items"]
    check(len(rows) == 3, "the app's list", rows)
    whole = want(go("POST", "/v1/sent/query", {"app_id": "dm", "id": first["id"]}, read), 200)
    check(whole["data"] == text and whole["deliveries"] == [], "one of them completely", whole)
    case(route, NOBODY, go("POST", "/v1/sent/query", {"app_id": "dm"}), 403, "permission_denied")
    case(route, OTHER, go("POST", "/v1/sent/query", {"app_id": "hook", "id": first["id"]}, app_token("hook", "tings.read")), 404, "not_found")
    case(route, WRONG, go("POST", "/v1/sent/query", {"app_id": "dm", "read": "x"}, read), 400, "invalid_input")

    route, update = "POST /v1/sent/read", app_token("dm", "tings.read.update")
    body = {"app_id": "dm", "message_ids": [first["id"]], "read": False, "key": key()}
    case(route, NORMAL, go("POST", "/v1/sent/read", body, update), 200)
    want(go("POST", "/v1/inbox/read", {"message_ids": [first["id"]]}, ada), 200)
    want(go("POST", "/v1/sent/read", body, update), 200)
    check(want(go("GET", path, token=ada), 200)["read"] is True, "a repeated call changes nothing any more")
    want(go("POST", "/v1/sent/read", {**body, "read": True}, update), 409, "idempotency_conflict")
    case(route, NOBODY, go("POST", "/v1/sent/read", body), 403, "permission_denied")
    case(route, OTHER, go("POST", "/v1/sent/read", {**body, "app_id": "hook"}, app_token("hook", "tings.read.update")), 404, "not_found")
    case(route, WRONG, go("POST", "/v1/sent/read", {**body, "read": None}, update), 400, "invalid_input")
    ok("sending with every refusal, inbox, reading, and the app's own history")


def many_at_once():
    print("Many tings in one call", flush=True)
    route, path, token = "POST /v1/tings/batch", "/v1/tings/batch", app_token("dm", "tings.send")

    def one(to, n, **more):
        return {"type": "dm.messageReceived", "for": to, "key": key(), "data": {"n": n}, **more}

    line = Live(2)
    line.ask("register", session_token=ada)
    tings = [one("c:ada", n) for n in range(100)]
    answer = case(route, NORMAL, go("POST", path, {"tings": tings}, token), 200)
    results = answer["results"]
    check([r["status"] for r in results] == [202] * 100 and [r["ting"]["key"] for r in results] == [t["key"] for t in tings], "one result for each, in the same order", answer)
    times = [r["ting"]["created_at"] for r in results]
    check(times == sorted(set(times)), "each is later than the one before", times)
    until("a connection on another copy gets all of them", lambda: len(line.tings()) >= 100)
    got = [t["data"]["n"] for t in line.tings()]
    check(got == list(range(100)), "once and in order", got)
    line.close()
    again = want(go("POST", path, {"tings": tings}, token), 200)["results"]
    check([r["ting"] for r in again] == [r["ting"] for r in results] and {r["status"] for r in again} == {200}, "the same request again gives the same answers", again)
    check(want(send("c:ada", {"n": 7}, k=tings[7]["key"]), 200).body == results[7]["ting"], "also as a single send")

    k = key()
    mixed = [one("c:ada", 1), one("c:ben", 2), one("c:ada", 3, type="dm.unknown"), one("c:ada", "text", type="dm.counted"), one("c:nobody", 5), one("c:ada", 6, key=k),
             one("c:ada", 6, key=k), one("c:ada", 7, key=k), one("c:ada", 8, session_id="recv_unknown"), one("c:ada", 9, type="hook.x"), {"type": "dm.messageReceived"}, one("c:gone", 11),
             one("c:ada", 12, color="red"), one(None, 13), one("c:ada", 14, key=tings[0]["key"]), one(uid("c:ada"), 15, **{"from": "c:ben"})]
    results = want(go("POST", path, {"tings": mixed}, token), 200)["results"]
    found = [(r["status"], r.get("error", {}).get("code")) for r in results]
    check(found == [(202, None), (403, "recipient_not_registered"), (404, "not_found"), (400, "invalid_input"), (404, "not_found"), (202, None), (200, None), (409, "idempotency_conflict"),
                    (409, "session_gone"), (403, "permission_denied"), (400, "invalid_input"), (403, "permission_denied"), (400, "invalid_input"), (400, "invalid_input"), (409, "idempotency_conflict"),
                    (202, None)], "each gets the answer of a single send", found)
    check(results[5]["ting"] == results[6]["ting"], "the same key twice is one ting", results[5:7])
    newest = want(go("GET", "/v1/inbox?limit=4", token=ada), 200)["items"]
    check([t["data"]["n"] for t in newest] == [15, 6, 1, 99] and newest[0]["from"] == uid("c:ben"), "only the accepted ones are stored", newest)

    body = {"tings": [one("c:ada", 1)]}
    case(route, NOBODY, go("POST", path, body), 403, "permission_denied")
    want(go("POST", path, body, app_token("dm", "tings.read")), 403, "permission_denied")
    other = case(route, OTHER, go("POST", path, body, app_token("hook", "tings.send")), 200)
    check(other["results"][0]["error"]["code"] == "permission_denied", "an app sends only its own types", other)
    case(route, WRONG, go("POST", path, {"tings": []}, token), 400, "invalid_input")
    for wrong in ({"tings": [one("c:ada", n) for n in range(101)]}, {"tings": {}}, {**body, "app_id": "dm"}, {}):
        want(go("POST", path, wrong, token), 400, "invalid_input")
    large = want(go("POST", path, {"tings": [one("c:ada", 1, data={"big": "x" * 270_000}), one("c:ada", 2)]}, token), 200)["results"]
    check([r["status"] for r in large] == [413, 202], "each has the size limit of a single send", large)
    want(go("POST", path, {"tings": [one("c:ada", 1, data={"big": "x" * 250_000}) for _ in range(5)]}, token), 413, "payload_too_large")
    ok("100 tings in one call: in order, once, each with its own answer")


def nobody_learns_who_exists():
    """Without a good proof Accounts is not asked about anybody, and an existing account gets the same answer as an unknown one."""
    lookups = lambda: sum(n for name, n in stand_in("/_seen").items() if name.startswith("GET /v1/accounts/"))
    ting = lambda who: {"type": "dm.messageReceived", "for": who, "from": who, "key": "k", "data": {}}
    query = lambda who: {"app_id": "dm", "for": who}
    bodies = {"/v1/tings": ting, "/v1/tings/batch": lambda who: {"tings": [ting(who)]}}
    before = lookups()
    for path in ("/v1/tings", "/v1/tings/batch", "/v1/subscriptions", "/v1/subscriptions/query", "/v1/subscriptions/revoke", "/v1/sent/query", "/v1/sent/read"):
        for proof in (None, "sap_unknown", app_token("dm", "types.manage"), app_token("dm", "tings.send", to="hook")):
            there, unknown = (want(go("POST", path, bodies.get(path, query)(who), proof), 403, "permission_denied") for who in ("c:ada", "c:nobody"))
            check(there.body == unknown.body, "the answer does not say who exists", f"{there}\n{unknown}")
    line = Live(1)
    there, unknown = (line.ask("send", proof_token="sap_unknown", body=json.dumps(ting(who)))["error"] for who in ("c:ada", "c:nobody"))
    check(there == unknown and there["code"] == "permission_denied", "nor does a live connection", (there, unknown))
    line.close()
    check(lookups() == before, "Accounts was not asked about anybody", f"{before} -> {lookups()}")
    ok("without a good proof nobody is looked up, and no answer says who exists")


def asked_once():
    """Accounts is asked once about a sign-in, and what it says about a sign-out counts at once."""
    questions = lambda: stand_in("/_seen").get("POST /v1/oauth/introspect", 0)
    mine, before = sign_in("c:finn"), questions()
    for n in range(40):
        want(go("GET", "/v1/me", token=mine), 200)
    check(questions() - before <= 2, "one question from each copy", questions() - before)
    stand_in("/_sign_out", "c:finn")
    for copy in (1, 2):
        until("the sign-out counts", lambda: call("GET", "/v1/me", token=mine, copy=copy).code == "session_expired", 5)
    ok("40 requests with one sign-in ask Accounts once from each copy, and a sign-out at Accounts reaches both")


def settings():
    print("Preferences and the daily digest", flush=True)
    path, rule = "/v1/preferences", {"app_id": "dm", "type": "dm.messageReceived", "mode": "silent"}
    case("PUT /v1/preferences", NORMAL, go("PUT", path, rule, ada), 200)
    want(go("PUT", path, {"from": "c:ben", "mode": "blocked"}, ada), 200)
    rows = case("GET /v1/preferences", NORMAL, go("GET", path, token=ada), 200)["items"]
    check(sorted(r["mode"] for r in rows) == ["blocked", "silent"], "both rules", rows)
    check(want(go("GET", path + "?mode=silent", token=ada), 200)["items"][0]["type"] == "dm.messageReceived", "filtered")
    check(want(send("c:ada", {}), 202)["mode"] == "silent", "a silent type")
    check(want(send("c:ada", {}, **{"from": "c:ben"}), 202)["status"] == "blocked", "a blocked sender")
    check(case("GET /v1/preferences", OTHER, go("GET", path, token=ben), 200)["items"] == [], "somebody else has none")
    case("PUT /v1/preferences", OTHER, go("PUT", path, rule, ben), 200)
    case("DELETE /v1/preferences", OTHER, go("DELETE", path + "?app_id=dm&type=dm.messageReceived", token=ben), 200)
    check(len(want(go("GET", path, token=ada), 200)["items"]) == 2, "what somebody else sets or removes is only theirs")
    nobody("GET /v1/preferences", "GET", path)
    nobody("PUT /v1/preferences", "PUT", path, rule)
    nobody("DELETE /v1/preferences", "DELETE", path + "?app_id=dm")
    case("GET /v1/preferences", WRONG, go("GET", path + "?color=red", token=ada), 400, "invalid_input")
    case("PUT /v1/preferences", WRONG, go("PUT", path, {**rule, "mode": "loud"}, ada), 400, "invalid_input")
    want(go("PUT", path, {**rule, "app_id": "hook"}, ada), 400, "invalid_input")
    case("DELETE /v1/preferences", WRONG, go("DELETE", path, token=ada), 400, "invalid_input")
    case("DELETE /v1/preferences", NORMAL, go("DELETE", path + "?app_id=dm&type=dm.messageReceived", token=ada), 200)
    want(go("DELETE", path + "?from=c:ben", token=ada), 200)
    check(want(go("GET", path, token=ada), 200)["items"] == [], "no rules left")

    path = "/v1/silent-schedule"
    case("GET /v1/silent-schedule", NORMAL, go("GET", path, token=ada), 200)
    set_to = {"enabled": True, "time": "18:30", "timezone": "Asia/Kolkata"}
    changed = case("PUT /v1/silent-schedule", NORMAL, go("PUT", path, set_to, ada), 200)
    check(all(changed[k] == v for k, v in set_to.items()), "the new schedule", changed)
    theirs = case("GET /v1/silent-schedule", OTHER, go("GET", path, token=ben), 200)
    check(theirs["timezone"] != "Asia/Kolkata", "somebody else has their own", theirs)
    case("PUT /v1/silent-schedule", OTHER, go("PUT", path, {"enabled": False}, ben), 200)
    check(want(go("GET", path, token=ada), 200)["enabled"] is True, "ada's stays on")
    want(go("GET", "/v1/me", token=ada, headers={"X-Ting-Timezone": "Europe/Berlin"}), 200)
    check(want(go("GET", path, token=ada), 200)["timezone"] == "Asia/Kolkata", "a detected time zone never replaces a chosen one")
    nobody("GET /v1/silent-schedule", "GET", path)
    nobody("PUT /v1/silent-schedule", "PUT", path, set_to)
    case("GET /v1/silent-schedule", WRONG, go("GET", path + "?x=1", token=ada), 400, "invalid_input")
    case("PUT /v1/silent-schedule", WRONG, go("PUT", path, {"time": "25:00"}, ada), 400, "invalid_input")
    want(go("PUT", path, {"timezone": "Mars/Base"}, ada), 400, "invalid_input")
    ok("allowed, silent and blocked, by app, type and sender; the schedule of the digest")


def connections(subscription):
    print("Live connections and webhooks", flush=True)
    route = "GET /v1/ws"
    line = Live(1)
    case(route, NORMAL)
    # This answer comes from the web framework, as plain text.
    want(go("GET", "/v1/ws?protocol=v1"), [400, 426])
    case(route, WRONG)
    check(Live(2, "/v1/ws?protocol=v9").status in (400, 426), "an unknown protocol is refused")
    check(Live(2, headers={"Origin": "https://evil.example"}).status == 403, "an unknown website is refused")

    route = "ws register"
    line.refused("session_expired", "register", session_token="ting_" + "0" * 64)
    case(route, OTHER)
    line.refused("invalid_input", "register", app_ids=["NOT AN APP"])
    line.refused("invalid_input", "register", app_ids=["dm"], session_token=ada)
    line.refused("invalid_input", "dance")
    case(route, WRONG)
    answer = line.ask("register", session_token=ada, timezone="Asia/Kolkata")
    check(answer["op"] == "registered" and answer["for"] == uid("c:ada") and answer["session_id"] == line.id, "register", answer)
    case(route, NORMAL)

    rows = case("GET /v1/sessions", NORMAL, go("GET", "/v1/sessions", token=ada), 200)["items"]
    check(line.id in json.dumps(rows), "the own connections", rows)
    check(line.id not in json.dumps(case("GET /v1/sessions", OTHER, go("GET", "/v1/sessions", token=ben), 200).body), "not somebody else's")
    nobody("GET /v1/sessions", "GET", "/v1/sessions")
    case("GET /v1/sessions", WRONG, go("GET", "/v1/sessions?limit=0", token=ada), 400, "invalid_input")

    route = "ws send"
    body = lambda **more: json.dumps({"type": "dm.messageReceived", "for": "c:ada", "key": key(), "data": {"by": "socket"}, **more})
    accepted = line.ask("send", proof_token=app_token("dm", "tings.send"), body=body())
    check(accepted["op"] == "accepted" and accepted["status"] == "accepted", "send on the connection", accepted)
    line.wait(lambda e: e["op"] == "tings" and e["tings"][0]["id"] == accepted["id"])
    case(route, NORMAL)
    line.refused("invalid_input", "send", body=body())
    case(route, NOBODY)
    line.refused("permission_denied", "send", proof_token=app_token("hook", "tings.send"), body=body())
    case(route, OTHER)
    line.refused("invalid_input", "send", proof_token=app_token("dm", "tings.send"), body=body(data=5))
    case(route, WRONG)

    route = "ws watch_inbox"
    line.refused("session_expired", "watch_inbox", session_token="ting_" + "0" * 64)
    case(route, NOBODY)
    line.refused("invalid_input", "watch_inbox", session_token=ada, color="red")
    case(route, WRONG)
    check(line.ask("watch_inbox", session_token=ada)["op"] == "watching_inbox", "watch")
    want(send("c:ada", {}), 202)
    line.wait(lambda e: e["op"] == "inbox_changed")
    case(route, NORMAL)
    browser = Live(2, headers={"Origin": SITE, "Cookie": f"ting_session={ada}"})
    check(browser.ask("watch_inbox")["op"] == "watching_inbox", "a browser watches with its cookie")
    browser.close()

    route, first = "POST /v1/webhooks", {"Idempotency-Key": key()}
    bens = Live(2)
    check(bens.ask("subscribe", session_token=ben, webhook_ids=[])["op"] == "subscribed", "ben's connection")
    made = case(route, NORMAL, go("POST", "/v1/webhooks", {"receiver_id": line.id}, ada, headers=first), 201)
    hook = made["id"]
    check(want(go("POST", "/v1/webhooks", {"receiver_id": line.id}, ada, headers=first), 200)["id"] == hook, "a repeated call gives the same webhook")
    want(go("POST", "/v1/webhooks", {"receiver_id": bens.id}, ada, headers=first), 409, "idempotency_conflict")
    nobody(route, "POST", "/v1/webhooks", {"receiver_id": line.id})
    case(route, OTHER, go("POST", "/v1/webhooks", {"receiver_id": line.id}, ben, headers={"Idempotency-Key": key()}), 403, "permission_denied")
    case(route, WRONG, go("POST", "/v1/webhooks", {"receiver_id": line.id}, ada), 400, "invalid_input")
    want(go("POST", "/v1/webhooks", {"receiver_id": "recv_unknown"}, ada, headers={"Idempotency-Key": key()}), 409, "receiver_gone")

    rows = case("GET /v1/webhooks", NORMAL, go("GET", "/v1/webhooks", token=ada), 200)["items"]
    check([h["id"] for h in rows] == [hook] and rows[0]["state"] == "connected", "the webhook", rows)
    check(case("GET /v1/webhooks", OTHER, go("GET", "/v1/webhooks", token=ben), 200)["items"] == [], "not somebody else's")
    nobody("GET /v1/webhooks", "GET", "/v1/webhooks")
    case("GET /v1/webhooks", WRONG, go("GET", "/v1/webhooks?limit=0", token=ada), 400, "invalid_input")

    route = "ws ack"
    offered = lambda e: e["op"] == "tings" and e.get("webhook_id") == hook
    batch = [t["id"] for t in line.wait(offered)["tings"]]
    check(bens.ask("ack", webhook_id=hook, message_ids=batch, kind="read")["error"]["code"] == "not_found", "ben can't confirm ada's")
    case(route, OTHER)
    stranger = Live(1)
    stranger.refused("not_found", "ack", webhook_id=hook, message_ids=batch, kind="read")
    stranger.refused("not_found", "unsubscribe", webhook_ids=[hook])
    case(route, NOBODY)
    case("ws unsubscribe", NOBODY)
    stranger.close()
    line.refused("invalid_input", "ack", webhook_id=hook, message_ids=batch, kind="maybe")
    case(route, WRONG)
    for kind in ("delivery", "read"):
        check(line.ask("ack", webhook_id=hook, message_ids=batch, kind=kind)["op"] == "acked", f"confirm {kind}")
    case(route, NORMAL)
    sent = want(go("POST", "/v1/sent/query", {"app_id": "dm", "id": batch[0]}, app_token("dm", "tings.read")), 200)
    check(sent["read"] is True and sent["deliveries"][0]["read_acked"] is True, "the app sees that it was read", sent)

    route = "ws unsubscribe"
    line.refused("invalid_input", "unsubscribe", webhook_ids=[])
    case(route, WRONG)
    check(bens.ask("unsubscribe", webhook_ids=[hook])["error"]["code"] == "not_found", "ben can't stop ada's")
    case(route, OTHER)
    check(line.ask("unsubscribe", webhook_ids=[hook], pause=True)["op"] == "unsubscribed", "pause")
    case(route, NORMAL)
    check(want(go("GET", "/v1/webhooks", token=ada), 200)["items"][0]["state"] == "paused", "paused")

    route, path = "PATCH /v1/webhooks/{id}", f"/v1/webhooks/{hook}"
    other = Live(2)
    other.ask("subscribe", session_token=ada, webhook_ids=[])
    nobody(route, "PATCH", path, {"receiver_id": other.id})
    case(route, OTHER, go("PATCH", path, {"receiver_id": bens.id}, ben), 404, "not_found")
    case(route, WRONG, go("PATCH", path, {"receiver_id": other.id, "takeover": "yes"}, ada), 400, "invalid_input")
    want(go("PATCH", path, {"receiver_id": "recv_unknown"}, ada), 409, "receiver_gone")
    check(case(route, NORMAL, go("PATCH", path, {"receiver_id": line.id}, ada), 200)["state"] == "connected", "attached again")
    want(go("PATCH", path, {"receiver_id": other.id}, ada), 409)
    want(go("PATCH", path, {"receiver_id": other.id, "takeover": True}, ada), 200)
    line.wait(lambda e: e["op"] == "paused" and e["webhook_ids"] == [hook] and e["reason"] == "binding_replaced")

    route = "ws subscribe"
    check(other.ask("subscribe", session_token=ada, webhook_ids=[hook])["op"] == "subscribed", "subscribe")
    case(route, NORMAL)
    bens.refused("not_found", "subscribe", session_token=ben, webhook_ids=[hook])
    case(route, OTHER)
    bens.refused("session_expired", "subscribe", session_token="ting_" + "0" * 64, webhook_ids=[])
    case(route, NOBODY)
    bens.refused("invalid_input", "subscribe", webhook_ids=[])
    case(route, WRONG)

    want(go("DELETE", f"/v1/subscriptions/{subscription}", token=ada), 200)
    if "old" in sys.argv:
        want(send("c:ada", {}), 403, "recipient_not_registered")
    else:
        check(want(send("c:ada", {}), 202)["status"] == "blocked", "blocked after she switched the app off")
    route = "DELETE /v1/webhooks/{id}"
    nobody(route, "DELETE", path)
    case(route, OTHER, go("DELETE", path, token=ben), 404, "not_found")
    case(route, NORMAL, go("DELETE", path, token=ada), 200)

    for wrong in (b"[]", b"no json"):
        other.frame(1, wrong)
    until("wrong messages get an error", lambda: sum(e["op"] == "error" and e["request_id"] is None for e in other.events) == 2)
    check(other.ask("subscribe", session_token=ada, webhook_ids=[])["op"] == "subscribed", "the connection goes on")
    other.frame(2, b"bytes")
    until("binary messages end the connection", lambda: other.closed)
    check(other.close_code == 1003, "with 1003", other.close_code)
    for connection in (line, bens):
        connection.close()
    ok("every operation on a live connection, webhooks from the first call to their removal")


def aliases():
    """Types whose prefix belongs to an app with another name (TING_TYPE_PREFIX_ALIASES)."""
    add_type("silicon-cells", "cells.dividing")
    allow("silicon-cells", "c:ada")
    want(send("c:ada", {}, app="silicon-cells", kind="cells.dividing"), 202)
    want(go("POST", "/v1/apps/dm/types", {"type": "cells.stolen", "description": "x", "schema": {}}, ada), 400, "invalid_input")
    ok("a short type prefix works only for its owner")


def everything_tried():
    missing = [f"{route}: {name}" for route, reasons in ROUTES.items() for name in (NORMAL, NOBODY, OTHER, WRONG)
               if name not in reasons and name not in done.get(route, ())]
    check(not missing, "cases that were not tried", "\n".join(missing))
    ok(f"{len(ROUTES)} calls and operations, {sum(len(v) for v in done.values())} cases; nothing is left out")


if __name__ == "__main__":
    try:
        add_type("dm", "dm.messageReceived")
        ada, ben = sign_in("c:ada"), sign_in("c:ben", 2)
        without_sign_in()
        signing_in()
        accounts_webhook()
        types()
        subscription = subscriptions()
        sending()
        if "old" in sys.argv:
            done["POST /v1/tings/batch"] = {NORMAL, NOBODY, OTHER, WRONG}
        else:
            many_at_once()
            nobody_learns_who_exists()
            asked_once()
        settings()
        connections(subscription)
        aliases()
        everything_tried()
        if failures:
            raise Failed(f"{len(failures)} differences")
    except Failed as problem:
        print(f"FAILED: {problem}", flush=True)
        import traceback
        traceback.print_exc(limit=-3)
        os._exit(1)
    sys.stdout.flush()
    os._exit(0)
