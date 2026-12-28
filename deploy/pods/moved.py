"""The checks of two-copies.sh with OLD_IMAGE: a server with SQLite is used, its files are moved, and the new server goes on with them.

`fill` runs against the old server, `practice` and `goes_on` against new ones.
"""
import json
import os
import sys
import time

from ting_test import Failed, Live, Receiver, add_type, allow, app_token, call, check, inbox, key, ok, send, sign_in, until, want

STATE = "/tmp/moved.json"
PEOPLE = ["c:ada", "c:ben", "si:scout"]
TEXT = {"text": "Grüße 👋", "deep": [{"a": None, "b": 1.5, "c": 12345678901234567890}], "nul": "a\u0000b"}


def seen(people, alone=False):
    """Everything that people and apps can read, apart from connections."""
    everything = {}
    for person, token in people.items():
        read = lambda path: want(call("GET", path, token=token), 200)
        everything[person] = {
            "me": read("/v1/me").body,
            "inbox": inbox(token, alone=alone),
            "subscriptions": read("/v1/subscriptions?limit=100")["items"],
            "preferences": read("/v1/preferences?limit=100")["items"],
            "schedule": read("/v1/silent-schedule").body,
            "webhooks": [{k: v for k, v in hook.items() if k not in ("state", "status", "receiver_id", "session_id", "updated_at")}
                         for hook in read("/v1/webhooks?limit=100")["items"]],
        }
    asked = want(call("POST", "/v1/sent/query", {"app_id": "dm", "limit": 100}, app_token("dm", "tings.read")), 200)
    everything["sent by dm"] = asked["items"]
    everything["types of dm"] = want(call("GET", "/v1/apps/dm/types"), 200)["items"]
    return everything


def fill():
    schema = {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}
    add_type("dm", "dm.messageReceived", schema)
    add_type("hook", "hook.eventReceived")
    people = {person: sign_in(person) for person in PEOPLE}
    ada = people["c:ada"]
    for person in PEOPLE:
        allow("dm", person)
    off = allow("hook", "c:ada")
    want(call("DELETE", f"/v1/subscriptions/{off}", token=ada), 200)
    want(call("PUT", "/v1/preferences", {"app_id": "dm", "mode": "silent"}, people["c:ben"]), 200)
    want(call("PUT", "/v1/preferences", {"from": "c:ben", "mode": "blocked"}, people["si:scout"]), 200)
    want(call("PUT", "/v1/silent-schedule", {"enabled": True, "time": "07:15", "timezone": "Asia/Kolkata"}, people["c:ben"]), 200)

    live = Live(1)
    check(live.ask("subscribe", session_token=ada, webhook_ids=[])["op"] == "subscribed", "sign in on the connection")
    hook = want(call("POST", "/v1/webhooks", {"receiver_id": live.id}, ada, 1, {"Idempotency-Key": key()}), 201)["id"]
    check(live.ask("subscribe", session_token=ada, webhook_ids=[hook])["op"] == "subscribed", "attach the webhook")

    def confirmed(ting, *kinds):
        mid = want(ting, 202)["id"]
        live.wait(lambda e: e["op"] == "tings" and e.get("webhook_id") == hook and mid in [t["id"] for t in e["tings"]])
        for kind in kinds:
            answer = live.ask("ack", webhook_id=hook, message_ids=[mid], kind=kind)
            check(answer["op"] != "error", f"confirm a ting ({kind})", answer)
        return mid

    finished = confirmed(send("c:ada", TEXT, metadata={"m": 1}, **{"from": "c:ben"}), "delivery", "read")
    # A webhook's ting is open until its receiver says "read". What the person read in the inbox doesn't count.
    waiting = [confirmed(send("c:ada", {"text": "only delivered"}), "delivery")]
    live.close()
    time.sleep(1)

    waiting += [want(send("c:ada", {"text": f"waiting {n}"}), 202)["id"] for n in range(120)]
    k = key()
    answer = want(send("c:ada", {"text": "with a key"}, k=k), 202).body
    waiting.append(answer["id"])
    for person in ("c:ben", "si:scout"):
        for n in range(3):
            want(send(person, {"text": f"{n}"}), 202)
    want(call("POST", "/v1/inbox/read", {"message_ids": [waiting[1]]}, ada), 200)
    with open(STATE, "w") as f:
        json.dump({"people": people, "hook": hook, "finished": finished, "waiting": waiting, "key": k, "answer": answer, "seen": seen(people)}, f)
    ok("sign-ins, subscriptions, preferences, a schedule, a webhook and 129 tings at the old server")


def the_same(state, alone=False):
    now = seen(state["people"], alone)
    for who, before in state["seen"].items():
        for what, rows in before.items() if isinstance(before, dict) else [("list", before)]:
            after = now[who][what] if isinstance(before, dict) else now[who]
            if rows != after:
                pairs = list(zip(rows, after)) if isinstance(rows, list) else [(rows, after)]
                differs = next(((a, b) for a, b in pairs if a != b), (f"{len(rows)} rows", f"{len(after)} rows"))
                check(False, f"{what} of {who} is not the same", "\n".join(json.dumps(x)[:900] for x in differs))


def practice():
    with open(STATE) as f:
        state = json.load(f)
    the_same(state, alone=True)
    receiver = Receiver(state["people"]["c:ada"], state["hook"])
    time.sleep(6)
    check(receiver.attached and not receiver.order, "a practice copy sends nothing", receiver.live.events)
    receiver.stop()
    ok("a practice copy shows all of it, and sends nothing")


def goes_on():
    with open(STATE) as f:
        state = json.load(f)
    ada, hook = state["people"]["c:ada"], state["hook"]
    the_same(state)
    ok("everybody is still signed in and sees exactly the same as before")
    again = want(send("c:ada", {"text": "with a key"}, k=state["key"]), 200)
    check(again.body == state["answer"], "a repeated key", f"{again}\n{state['answer']}")
    want(send("c:ada", {"text": "another"}, k=state["key"]), 409, "idempotency_conflict")
    want(send("c:ada", {"text": 1}), 400)
    check(want(send("si:scout", {"text": "x"}, **{"from": "c:ben"}), 202)["status"] == "blocked", "a block still counts")
    check(want(send("c:ben", {"text": "x"}), 202)["silent"] is True, "silent is still silent")
    check(want(send("c:ada", {}, app="hook", kind="hook.eventReceived"), 202)["status"] == "blocked", "an app that was off stays off")
    ok("keys, schemas and everybody's choices still count")

    receiver = Receiver(ada, hook)
    new = want(send("c:ada", {"text": "new"}), 202)["id"]
    got = lambda: [t["id"] for t in receiver.order]
    until("the new ting at the webhook", lambda: new in got(), 30)
    expected = state["waiting"] + [new]
    check(state["finished"] not in got(), "a confirmed ting does not come again")
    check(got() == expected, "the webhook gets what was still waiting, in order, and then the new one", f"{len(got())} of {len(expected)}")
    receiver.stop()
    ok(f"the webhook gets the {len(expected) - 1} tings that were waiting, in order, and then a new one")


if __name__ == "__main__":
    code = 0
    try:
        {"fill": fill, "practice": practice, "goes_on": goes_on}[sys.argv[1]]()
    except Failed as problem:
        print(f"FAILED: {problem}", flush=True)
        code = 1
    os._exit(code)  # threads of a failed step must not keep it alive
