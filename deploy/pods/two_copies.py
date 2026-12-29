"""The checks of two-copies.sh: two copies of Ting work as one, and nothing gets lost or out of order.

Each step is one run: `python two_copies.py together`. What a later step needs is kept in /tmp/state.json.
"""
import json
import statistics
import sys
import threading
import time
from datetime import datetime, timedelta, timezone

import ting_test
from ting_test import (Balancer, Failed, Live, Receiver, add_type, allow, app_token, browser_login, call, check, in_order, inbox, key, ok, send,
                       sign_in, slt, stand_in, together, until, want)

STATE = "/tmp/state.json"


def keep(**values):
    try:
        with open(STATE) as f:
            old = json.load(f)
    except FileNotFoundError:
        old = {}
    with open(STATE, "w") as f:
        json.dump({**old, **values}, f)


def kept():
    with open(STATE) as f:
        return json.load(f)


def numbers(tings):
    return [t["data"].get("n") for t in tings]


# 1. What copy 1 saves, copy 2 can read at once -------------------------------------------------------

def shared_records():
    print("1. What one copy saves, the other can read at once", flush=True)
    ada = sign_in("c:ada", 1)
    want(call("GET", "/v1/me", token=ada, copy=2), 200)
    ok("a sign-in at copy 1 is valid at copy 2")

    operation, token = {"Idempotency-Key": key()}, {"slt": slt("c:ben", wait=2)}
    a, b = together([lambda c=c: call("POST", "/v1/session", token, copy=c, headers=operation) for c in (1, 2)])
    check(sorted([a.status, b.status]) == [200, 201] and a["session_token"] == b["session_token"], "the same sign-in at both copies at once", f"{a}\n{b}")
    ok("the same sign-in at both copies at the same moment gives one session")

    _, state, browser = browser_login("next=/inbox")
    back = f"/v1/session/callback?state={state}&code={slt('c:cleo')}"
    done = call("GET", back, copy=2, headers=browser)
    want(done, 303)
    cookie = next(v for k, v in done.headers.items() if k.lower() == "set-cookie" and v.startswith("ting_session=")).split(";")[0]
    want(call("GET", "/v1/me", copy=1, headers={"Cookie": cookie}), 200)
    again = want(call("GET", back, copy=1, headers=browser), 303)
    check(again.headers["Location"] == done.headers["Location"] and "Set-Cookie" not in again.headers, "a finished sign-in only leads to the page", dict(again.headers))
    ok("a browser sign-in can begin at copy 1 and end at copy 2, once")

    add_type("dm", "dm.messageReceived", copy=1)
    check(any(t["type"] == "dm.messageReceived" for t in want(call("GET", "/v1/apps/dm/types", copy=2), 200)["items"]), "the type at copy 2")
    grant = allow("dm", "c:ada", 1)
    first = want(send("c:ada", {"n": "first"}, copy=2), 202)
    check([t["id"] for t in inbox(ada, 1)] == [first["id"]], "the inbox at copy 1", first)
    want(call("PUT", "/v1/preferences", {"app_id": "dm", "mode": "blocked"}, ada, 1), 200)
    check(want(send("c:ada", copy=2), 202)["status"] == "blocked", "a block set at copy 1 counts at copy 2")
    want(call("DELETE", "/v1/preferences?app_id=dm", token=ada, copy=2), 200)
    ok("types, subscriptions, tings and preferences")

    ids = set()
    for _ in range(20):
        same = key()
        a, b = together([lambda c=c: send("c:ada", {"n": "same"}, copy=c, k=same) for c in (1, 2)])
        check(sorted([a.status, b.status]) == [200, 202] and a.body == b.body, "the same answer from both copies", f"{a}\n{b}")
        ids.add(a["id"])
    check(sum(t["id"] in ids for t in inbox(ada)) == 20, "20 keys sent to both copies at once make 20 tings")
    want(send("c:ada", {"n": "other"}, copy=2, k=same), 409, "idempotency_conflict")
    ok("the same key at both copies at the same moment makes one ting and the same answer")

    other = sign_in("c:ada", 1)
    want(call("DELETE", "/v1/session", token=other, copy=2), 200)
    want(call("GET", "/v1/me", token=other, copy=1), 401)
    ok("a sign-out at copy 2 counts at copy 1")
    keep(ada=ada, grant=grant, first=first["id"])
    return ada


# 2. Live connections --------------------------------------------------------------------------------

def live(ada):
    print("2. A message for a live connection arrives, whichever copy sends it", flush=True)
    here, there = Live(1), Live(2)
    for connection in (here, there):
        answer = connection.ask("register", session_token=ada)
        check(answer["op"] == "registered", "register", answer)
    sessions = want(call("GET", "/v1/sessions", token=ada, copy=2), 200)["items"]
    check({here.id, there.id} <= {s.get("session_id") or s.get("id") for s in sessions}, "copy 2 lists the connections of both copies", sessions)

    delays = []
    for n in range(40):
        sender, listener = (2, here) if n % 2 else (1, there)
        start = time.monotonic()
        mid = want(send("c:ada", {"n": n}, copy=sender), 202)["id"]
        listener.wait(lambda e: e["op"] == "tings" and any(t["id"] == mid for t in e["tings"]), 10)
        delays.append((time.monotonic() - start) * 1000)
    ok(f"40 tings reach the other copy's connection, usually {statistics.median(delays):.0f} ms after the call began, at most {max(delays):.0f} ms")

    receiver = Receiver(ada, pick=lambda: 1)
    before = len(here.tings())
    began = time.monotonic()
    sent = together([lambda t=t: [want(send("c:ada", {"t": t, "n": n}, copy=1 + (t + n) % 2), 202)["id"] for n in range(30)] for t in range(10)])
    speed = 300 / (time.monotonic() - began)
    everything = {mid for ids in sent for mid in ids}
    for name, got in [("copy 1", lambda: here.tings()[before:]), ("copy 2", lambda: there.tings()[before:]),
                      ("the webhook", lambda: [t for t in receiver.order if t["id"] in everything])]:
        until(f"all 300 tings at {name}", lambda: everything <= {t["id"] for t in got()}, 30)
        in_order([t for t in got() if t["id"] in everything], name)
    ok(f"300 tings from 10 senders through both copies ({speed:.0f} a second): both connections and a webhook get each once and in order")

    watcher = Live(1)
    check(watcher.ask("watch_inbox", session_token=ada)["op"] == "watching_inbox", "watch the inbox")
    want(send("c:ada", copy=2), 202)
    watcher.wait(lambda e: e["op"] == "inbox_changed", 5)
    ok("a watched inbox at copy 1 hears about a ting sent at copy 2")

    guest = Live(1)
    check(guest.ask("register", app_ids=["dm"])["op"] == "registered", "register without an account")
    mid = want(send(None, copy=2, session_id=guest.id), 202)["id"]
    guest.wait(lambda e: e["op"] == "tings" and e["tings"][0]["id"] == mid)
    guest.close()
    until("the closed connection is gone at copy 2", lambda: send(None, copy=2, session_id=guest.id).code == "session_gone", 15)
    ok("a connection without an account is reached through the other copy, and is gone everywhere after it closes")

    want(call("DELETE", f"/v1/webhooks/{receiver.hook}", token=ada, copy=2), 200)
    receiver.live.wait(lambda e: e["op"] == "paused" and receiver.hook in e["webhook_ids"], 10)
    receiver.stop()
    ok("a webhook removed at copy 2 stops at copy 1")

    second = sign_in("c:ada", 2)
    leaving = Receiver(second, pick=lambda: 1)
    want(call("DELETE", "/v1/session", token=second, copy=2), 200)
    leaving.live.wait(lambda e: e["op"] == "paused" and leaving.hook in e["webhook_ids"], 10)
    mid = want(send("c:ada", copy=2), 202)["id"]
    here.wait(lambda e: e["op"] == "tings" and any(t["id"] == mid for t in e["tings"]))
    time.sleep(1)
    check(mid not in leaving.times, "nothing more arrives after the sign-out")
    leaving.stop()
    ok("a sign-out at copy 2 stops the webhooks of that sign-in at copy 1")
    for connection in (here, there, watcher):
        connection.close()


# 3. Timed work ----------------------------------------------------------------------------------------

def digest():
    print("3. Timed work happens once", flush=True)
    dan = sign_in("c:dan", 1)
    allow("dm", "c:dan", 2)
    want(call("PUT", "/v1/preferences", {"app_id": "dm", "mode": "silent"}, dan, 1), 200)
    now = datetime.now(timezone.utc)
    at = (now + timedelta(minutes=1 if now.second < 40 else 2)).strftime("%H:%M")
    want(call("PUT", "/v1/silent-schedule", {"time": at, "timezone": "UTC"}, dan, 2), 200)
    listeners = [Live(1), Live(2)]
    for connection in listeners:
        connection.ask("register", session_token=dan)
    receiver = Receiver(dan, pick=lambda: 2)
    ids = [want(send("c:dan", {"n": n}, copy=1 + n % 2), 202)["id"] for n in range(120)]
    time.sleep(1)
    check(not any(c.tings() for c in listeners) and not receiver.order, "silent tings wait")
    print(f"        waiting for {at} UTC", flush=True)
    for name, got in [("copy 1", listeners[0].tings), ("copy 2", listeners[1].tings), ("the webhook", lambda: receiver.order)]:
        until(f"the digest at {name}", lambda: len(got()) >= 120, 150)
    time.sleep(12)
    for name, got in [("copy 1", listeners[0].tings()), ("copy 2", listeners[1].tings()), ("the webhook", receiver.order)]:
        check([t["id"] for t in got] == ids, f"the digest at {name} has every ting once and in order", numbers(got))
    check(set(receiver.times.values()) == {1}, "the webhook got nothing twice", receiver.times)
    receiver.stop()
    for connection in listeners:
        connection.close()
    ok("a daily digest with 120 tings arrives once at both connections and the webhook, and stays once for 12 more seconds")


# 4. A copy stops in the middle of work --------------------------------------------------------------

class Load:
    """Eight senders and three listeners that go on until they are told to stop."""

    def __init__(self, person, forgiving):
        self.person, self.forgiving, self.balancer = person, forgiving, Balancer()
        self.token = sign_in(person, 2)
        allow("dm", person, 2)
        self.sent, self.again, self.wrong, self.stopping = {}, 0, [], False
        self.receivers = [Receiver(self.token, pick=lambda: 1 if self.balancer.ready[1] else 2), Receiver(self.token, pick=lambda: 2)]
        check(self.receivers[0].live.copy == 1, "the first receiver is connected to copy 1")
        self.direct = Live(1)
        self.direct.ask("register", session_token=self.token)
        self.threads = [threading.Thread(target=self.work, args=(n,)) for n in range(8)]
        for t in self.threads:
            t.start()

    def work(self, sender):
        n = 0
        while not self.stopping:
            n += 1
            k, tries = f"{sender}-{n}-{key()}", 0
            while True:
                try:
                    # Every tenth request is still running when the copy is told to stop.
                    slow = app_token("dm", "tings.send", wait=3 if n % 10 == 0 else 0)
                    answer = send(self.person, {"sender": sender, "n": n}, copy=self.balancer.pick(), k=k, token=slow)
                    if answer.status in (200, 202):
                        self.sent[answer["id"]] = (sender, n)
                        break
                    problem = str(answer)
                except OSError as error:
                    problem = repr(error)
                tries += 1
                self.again += 1
                if not self.forgiving or tries > 60:
                    self.wrong.append(problem)
                    break
                time.sleep(0.5)
            time.sleep(0.02)

    def finish(self, seconds):
        time.sleep(seconds)
        self.stopping = True
        for t in self.threads:
            t.join()
        self.balancer.stopping = True
        check(not self.wrong, "a request failed", self.wrong[:5])
        everything = set(self.sent)
        stored = [t for t in inbox(self.token, 2, alone=True) if t["data"].get("sender") is not None]
        check({t["id"] for t in stored} == everything and len(stored) == len(everything), "the inbox has exactly the accepted tings",
              f"{len(stored)} stored, {len(everything)} accepted")
        for n, receiver in enumerate(self.receivers):
            until(f"all {len(everything)} tings at webhook {n + 1}", lambda: everything <= set(receiver.times), 60)
            in_order(receiver.order, f"webhook {n + 1}")
            receiver.stop()
        extra = sum(count - 1 for r in self.receivers for count in r.times.values())
        return len(everything), extra


def stopping():
    load = Load("si:scout", forgiving=False)
    time.sleep(3)
    print("RUNNING", flush=True)
    count, extra = load.finish(20)
    code = load.direct.close_code
    check(code == 1012, "the live connection is told to connect again (1012)", code)
    check(load.receivers[0].breaks and load.receivers[0].live.copy == 2, "the receiver moved to copy 2")
    ok(f"no request failed; all {count} tings are stored and reached both webhooks in order ({extra} came twice, which receivers sort out)")
    ok("the connections at copy 1 were closed with 1012, and the receiver went on at copy 2")


def frozen():
    """Copy 1 stands still for 25 seconds, longer than the others wait for it, and then goes on."""
    load = Load("si:pia", forgiving=True)
    time.sleep(3)
    print("RUNNING", flush=True)
    count, extra = load.finish(35)
    check(load.direct.close_code == 1012, "the woken copy lets its connections start again", load.direct.close_code)
    ok(f"all {count} accepted tings are stored once and reached both webhooks in order; the woken copy handed out nothing of its own ({extra} came twice)")


def one_type():
    ting_test.only = 1
    add_type("dm", "dm.messageReceived")


def alone(person, how):
    ting_test.only = 1
    load = Load(person, forgiving=True)
    time.sleep(3)
    print("RUNNING", flush=True)
    count, extra = load.finish(25)
    check(load.receivers[0].breaks, "the connection broke and came back")
    check(load.again, "some calls had to be repeated")
    ok(f"the only copy {how} and starts again: all {count} accepted tings are stored once and reached both webhooks in order; "
       f"{load.again} calls had to be repeated, {extra} tings came twice")


def killed():
    load = Load("si:otto", forgiving=True)
    time.sleep(3)
    print("RUNNING", flush=True)
    count, extra = load.finish(30)
    ok(f"all {count} accepted tings are stored once and reached both webhooks in order; {load.again} calls had to be repeated, {extra} tings came twice")


def offline():
    """Accounts does not answer: the copies stay ready, who was just here goes on, and others are told to try again."""
    print("Accounts does not answer", flush=True)
    known, new = sign_in("c:ada"), sign_in("c:ada")
    want(call("GET", "/v1/me", token=known), 200)
    stand_in("/_down", "yes")
    try:
        for copy in (1, 2):
            want(call("GET", "/readyz", copy=copy), 200)
        want(call("GET", "/v1/me", token=known), 200)
        answer = want(call("GET", "/v1/me", token=new), 503)
        check(answer["error"]["retryable"] is True, "callers may try again", answer)
        want(send("c:ada"), 503)
        slow = together([lambda c=c: call("GET", "/v1/apps/dm/types", copy=c) for c in (1, 2) * 10])
        check(all(a.status == 200 for a in slow), "what needs no Accounts still works")
    finally:
        stand_in("/_down", "no")
    want(call("GET", "/v1/me", token=new), 200)
    ok("both copies stay ready, know who was just here, say 503 to others and go on when it is back, and nobody is signed out")


# 5. Both start again with nothing kept ----------------------------------------------------------------

def before_restart():
    ada = kept()["ada"]
    receiver = Receiver(ada, pick=lambda: 1)
    want(send("c:ada", {"n": "taken"}, copy=2), 202)
    until("the webhook works", lambda: receiver.order)
    receiver.stop()
    until("the webhook is disconnected", lambda: any(h["id"] == receiver.hook and h["state"] == "disconnected"
                                                     for h in want(call("GET", "/v1/webhooks", token=ada, copy=2), 200)["items"]), 20)
    waiting = [want(send("c:ada", {"n": f"waiting {n}"}, copy=1 + n % 2), 202)["id"] for n in range(150)]
    k = key()
    answer = want(send("c:ada", {"n": "once"}, k=k), 202)
    keep(hook=receiver.hook, waiting=waiting, key=k, answer=answer.body, inbox=[t["id"] for t in inbox(ada)])


def again():
    print("5. Both copies start again with nothing kept", flush=True)
    state = kept()
    ada = state["ada"]
    for copy in (1, 2):
        want(call("GET", "/v1/me", token=ada, copy=copy), 200)
    check([t["id"] for t in inbox(ada)] == state["inbox"], "the same inbox")
    check(want(send("c:ada", {"n": "once"}, k=state["key"], copy=2), 200).body == state["answer"], "an old key gets its old answer")
    receiver = Receiver(ada, state["hook"], pick=lambda: 2)
    until("everything that waited", lambda: set(state["waiting"]) <= set(receiver.times), 30)
    in_order(receiver.order, "the webhook")
    receiver.stop()
    ok("sign-ins, inbox and keys are still there, and a webhook gets the 150 tings that waited for it, in order")


def expired():
    """two-copies.sh put very old tings into the database before the restart."""
    ada = kept()["ada"]
    gone = lambda: not any(t["id"].startswith("msg_old") for t in inbox(ada))
    until("the clean-up at the start", gone, 20)
    ok("the clean-up of expired tings ran")


STEPS = {"one_type": one_type, "alone_stopping": lambda: alone("c:eve", "stops"), "alone_killed": lambda: alone("c:finn", "crashes"), "frozen": frozen,
         "stopping": stopping, "killed": killed, "offline": offline, "before_restart": before_restart, "again": again, "expired": expired}

if __name__ == "__main__":
    try:
        if sys.argv[1] == "together":
            person = shared_records()
            live(person)
            digest()
        else:
            STEPS[sys.argv[1]]()
    except Failed as problem:
        print(f"FAILED: {problem}", flush=True)
        # Threads of a failed step must not keep it alive.
        import os
        os._exit(1)
    import os
    sys.stdout.flush()
    os._exit(0)
