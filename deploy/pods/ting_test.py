"""What the tests of the running image share: made-up people, tokens, HTTP calls and live connections. Python's own library only."""
import base64
import http.client
import json
import os
import secrets
import socket
import ssl
import struct
import threading
import time
import traceback
import urllib.parse
import uuid

PEOPLE = ["c:ada", "c:ben", "c:cleo", "c:dan", "c:eve", "c:finn", "c:gone", "si:scout", "si:otto", "si:pia"]
AUTHORS = {"dm": ["c:ada"], "hook": ["c:ada", "c:ben"], "silicon-cells": ["c:ben"]}


def uid(handle):
    """The account's number, always the same for the same name."""
    return str(uuid.uuid5(uuid.NAMESPACE_URL, handle))


def made_up(prefix, **claims):
    text = json.dumps({**claims, "nonce": secrets.token_hex(6)}).encode()
    return prefix + base64.urlsafe_b64encode(text).decode().rstrip("=")


def slt(user, **more):
    return made_up("slt_", user=user, **more)


def browser_login(query, copy=1):
    """Starts a sign-in with a browser: the answer, the state in its address, and the browser's own cookie."""
    begin = call("GET", f"/v1/session/login?{query}", copy=copy)
    want(begin, 302)
    state = urllib.parse.parse_qs(urllib.parse.urlsplit(begin.headers["Location"]).query)["state"][0]
    return begin, state, {"Cookie": begin.headers["Set-Cookie"].split(";")[0]}


def app_token(app, *scopes, user=None, **more):
    return made_up("sap_", app=app, scopes=scopes, user=user, **more)


class Failed(Exception):
    pass


failures = []


def ok(text):
    print(f"  ok    {text}", flush=True)


def check(fits, text, detail=""):
    if fits:
        return
    if not os.environ.get("KEEP_GOING"):
        raise Failed(f"{text}\n{str(detail)[:3000]}")
    # One run then shows every difference instead of only the first.
    where = traceback.extract_stack()[-4:-1]
    failures.append(text)
    print(f"  WRONG {text}\n        {str(detail)[:700]}\n        {' < '.join(f'{f.name}:{f.lineno}' for f in reversed(where))}", flush=True)


def until(text, fits, seconds=10):
    """Waits until something is so, and returns it."""
    end = time.monotonic() + seconds
    while True:
        value = fits()
        if value:
            return value
        if time.monotonic() > end:
            raise Failed(f"not within {seconds} s: {text}")
        time.sleep(0.05)


class Answer:
    def __init__(self, status, headers, data, asked):
        self.status, self.headers, self.data, self.asked = status, headers, data, asked
        try:
            self.body = json.loads(data) if data else None
        except ValueError:
            self.body = None

    def __getitem__(self, key):
        return self.body[key]

    @property
    def code(self):
        return (self.body or {}).get("error", {}).get("code") if isinstance(self.body, dict) else None

    def __str__(self):
        return f"{self.asked} -> {self.status} {self.data[:1500]!r}"


only = None  # a step with one copy sets this to 1


def host(copy):
    return f"ting-{only or copy}"


def call(method, path, body=None, token=None, copy=1, headers=None, raw=None, timeout=40):
    head = dict(headers or {})
    if token:
        head["Authorization"] = f"Bearer {token}"
    if body is not None:
        raw = json.dumps(body).encode()
    if raw is not None:
        head.setdefault("Content-Type", "application/json")
    connection = http.client.HTTPConnection(host(copy), 8080, timeout=timeout)
    try:
        connection.request(method, path, raw, head)
        r = connection.getresponse()
        return Answer(r.status, r.headers, r.read(), f"{method} {path} at copy {copy}")
    finally:
        connection.close()


def want(answer, status, code=None):
    statuses = status if isinstance(status, (list, tuple)) else [status]
    check(answer.status in statuses and (code is None or answer.code == code), f"expected {status} {code or ''}", answer)
    return answer


def key():
    return secrets.token_hex(16)


def sign_in(user, copy=1, **more):
    return want(call("POST", "/v1/session", {"slt": slt(user, **more)}, copy=copy, headers={"Idempotency-Key": key()}), 201)["session_token"]


def allow(app, user, copy=1):
    """The person lets an app notify them, and gets the subscription's id."""
    answer = call("POST", "/v1/subscriptions", {"app_id": app, "for": user}, app_token(app, "subscriptions.register", user=user), copy)
    return want(answer, [200, 201])["id"]


def add_type(app, name, schema=None, copy=1):
    body = {"type": name, "description": "Made by the test", "schema": schema or {"type": "object"}}
    return want(call("POST", f"/v1/apps/{app}/types", body, app_token(app, "types.manage"), copy), [200, 201, 409])


def send(to, data=None, app="dm", kind="dm.messageReceived", copy=1, k=None, timeout=40, token=None, **more):
    body = {"type": kind, "key": k or key(), "data": data or {}, **more}
    if to:
        body["for"] = to
    return call("POST", "/v1/tings", body, token or app_token(app, "tings.send"), copy, timeout=timeout)


def inbox(token, copy=1, alone=False, **filters):
    """The whole inbox, page by page and every page at the next copy, unless this copy is alone."""
    rows, cursor = [], None
    while True:
        query = "&".join(f"{k}={v}" for k, v in {"limit": 100, **filters, **({"cursor": cursor} if cursor else {})}.items())
        page = want(call("GET", f"/v1/inbox?{query}", token=token, copy=copy), 200)
        rows += page["items"]
        cursor = page.body.get("next_cursor")
        copy = copy if alone else 3 - copy
        if not cursor:
            return rows


def stand_in(path, raw=""):
    """Talks to the stand-in for Accounts itself."""
    context = ssl.create_default_context(cafile="/certs/ca.pem")
    connection = http.client.HTTPSConnection("backend.accounts.teamofsilicons.com", timeout=10, context=context)
    connection.request("POST", path, raw)
    return json.loads(connection.getresponse().read())


class Live:
    """A live connection (WebSocket) to one copy. It answers pings and keeps everything it receives."""

    def __init__(self, copy=1, path="/v1/ws?protocol=v1", headers=None):
        self.copy, self.events, self.news = copy, [], threading.Condition()
        self.closed, self.close_code, self.writing = False, None, threading.Lock()
        self.socket = socket.create_connection((host(copy), 8080), 10)
        head = {"Host": host(copy), "Upgrade": "websocket", "Connection": "Upgrade", "Sec-WebSocket-Version": "13",
                "Sec-WebSocket-Key": base64.b64encode(os.urandom(16)).decode(), **(headers or {})}
        self.socket.sendall((f"GET {path} HTTP/1.1\r\n" + "".join(f"{k}: {v}\r\n" for k, v in head.items()) + "\r\n").encode())
        self.stream = self.socket.makefile("rb")
        self.status = int(self.stream.readline().split()[1])
        while self.stream.readline().strip():
            pass
        if self.status != 101:
            self.closed = True
            return
        self.socket.settimeout(None)
        threading.Thread(target=self.listen, daemon=True).start()
        self.id = self.wait(lambda e: e["op"] == "ready", 10)["session_id"]

    def frame(self, opcode, data):
        size = len(data)
        length = bytes([0x80 | size]) if size < 126 else b"\xfe" + struct.pack(">H", size) if size < 65536 else b"\xff" + struct.pack(">Q", size)
        mask = os.urandom(4)
        body = (int.from_bytes(data, "big") ^ int.from_bytes((mask * (size // 4 + 1))[:size], "big")).to_bytes(size, "big") if size else b""
        with self.writing:
            self.socket.sendall(bytes([0x80 | opcode]) + length + mask + body)

    def listen(self):
        try:
            while True:
                first, second = self.stream.read(2)
                size = second & 127
                if size == 126:
                    size = struct.unpack(">H", self.stream.read(2))[0]
                elif size == 127:
                    size = struct.unpack(">Q", self.stream.read(8))[0]
                data = self.stream.read(size)
                if first & 15 == 9:
                    self.frame(10, data)
                elif first & 15 == 8:
                    self.close_code = struct.unpack(">H", data[:2])[0] if len(data) > 1 else 1005
                    self.frame(8, data[:2])
                    break
                elif first & 15 == 1:
                    event = json.loads(data)
                    self.received(event)
                    with self.news:
                        self.events.append(event)
                        self.news.notify_all()
        except (OSError, ValueError):
            pass
        with self.news:
            self.closed = True
            self.news.notify_all()
        self.socket.close()

    def received(self, event):
        """For a receiver that does something at once."""

    def wait(self, fits, seconds=10):
        """The first event that fits, whether it is already here or still comes."""
        end, looked = time.monotonic() + seconds, 0
        with self.news:
            while True:
                for event in self.events[looked:]:
                    if fits(event):
                        return event
                looked = len(self.events)
                left = end - time.monotonic()
                if self.closed or left <= 0:
                    raise Failed(f"{'closed' if self.closed else f'nothing within {seconds} s'}; events: {json.dumps(self.events[-5:])[:2000]}")
                self.news.wait(left)

    def say(self, op, **fields):
        request = secrets.token_hex(8)
        self.frame(1, json.dumps({"op": op, "request_id": request, **fields}).encode())
        return request

    def ask(self, op, **fields):
        request = self.say(op, **fields)
        return self.wait(lambda e: e.get("request_id") == request, 35)

    def refused(self, code, op, **fields):
        answer = self.ask(op, **fields)
        check(answer["op"] == "error" and answer["error"]["code"] == code, f"{op} should be refused with {code}", answer)

    def tings(self, op=("tings", "silent_digest"), hook=None):
        with self.news:
            return [t for e in self.events if e["op"] in op and e.get("webhook_id") == hook for t in e["tings"]]

    def paused(self):
        with self.news:
            return [e for e in self.events if e["op"] == "paused"]

    def close(self):
        self.closed = True
        try:
            self.socket.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass


class Receiver:
    """Works like the installed receiver: takes a webhook's tings, confirms them, and connects again after a break.

    `pick` says which copy to try next. Every ting is kept in the order in which it first arrived.
    """

    def __init__(self, token, hook=None, pick=lambda: 1):
        self.token, self.hook, self.pick = token, hook, pick
        self.order, self.times, self.breaks, self.stopping = [], {}, [], False
        self.lifecycle = threading.Lock()
        self.live = None
        self.connect()
        threading.Thread(target=self.keep, daemon=True).start()

    def connect(self):
        with self.lifecycle:
            if self.stopping:
                return
            outer = self

            class Taking(Live):
                def received(self, event):
                    if event.get("webhook_id") and event["op"] in ("tings", "silent_digest"):
                        ids = [t["id"] for t in event["tings"]]
                        for t in event["tings"]:
                            outer.times[t["id"]] = outer.times.get(t["id"], 0) + 1
                            if outer.times[t["id"]] == 1:
                                outer.order.append(t)
                        for kind in ("delivery", "read"):
                            self.say("ack", webhook_id=event["webhook_id"], message_ids=ids, kind=kind)

            self.live = Taking(self.pick())
            answer = self.live.ask("subscribe", session_token=self.token, webhook_ids=[])
            check(answer["op"] == "subscribed", "sign in on the connection", answer)
            if self.hook is None:
                made = call("POST", "/v1/webhooks", {"receiver_id": self.live.id}, self.token, 3 - self.live.copy, {"Idempotency-Key": key()})
                self.hook = want(made, 201)["id"]
            self.attached = self.attach()

    def attach(self):
        return self.live.ask("subscribe", session_token=self.token, webhook_ids=[self.hook])["op"] == "subscribed"

    def keep(self):
        while not self.stopping:
            time.sleep(0.2)
            try:
                if self.live.closed:
                    if not self.breaks or self.breaks[-1][0] is not self.live:
                        self.breaks.append((self.live, self.live.close_code))
                    if self.stopping:
                        return
                    self.connect()
                elif not self.attached:
                    time.sleep(1)
                    self.attached = self.attach()
            except (OSError, ValueError, IndexError, Failed):
                time.sleep(0.5)

    def stop(self):
        self.stopping = True
        with self.lifecycle:
            self.live.close()


class Balancer:
    """Chooses copies like a load balancer: only those that say they are ready, one after the other."""

    def __init__(self):
        self.ready, self.turn, self.stopping = {1: True, 2: True}, 0, False
        threading.Thread(target=self.watch, daemon=True).start()

    def watch(self):
        while not self.stopping:
            for copy in (1, 2):
                try:
                    self.ready[copy] = call("GET", "/readyz", copy=copy, timeout=1).status == 200
                except OSError:
                    self.ready[copy] = False
            time.sleep(0.5)

    def pick(self):
        good = [copy for copy in (1, 2) if self.ready[copy]] or [2]
        self.turn += 1
        return good[self.turn % len(good)]


def together(jobs):
    """Runs all jobs at the same moment and returns their results in the same order."""
    results, start = [None] * len(jobs), threading.Barrier(len(jobs))

    def run(n, job):
        start.wait()
        try:
            results[n] = job()
        except Exception as error:  # noqa: BLE001 - it is raised again below
            results[n] = error

    threads = [threading.Thread(target=run, args=(n, job)) for n, job in enumerate(jobs)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    for r in results:
        if isinstance(r, Exception):
            raise r
    return results


def in_order(tings, text):
    """Nothing twice, and never an older ting after a newer one."""
    marks = [(t["created_at"], t["id"]) for t in tings]
    check(len(set(marks)) == len(marks), f"{text}: a ting came twice", marks)
    check(marks == sorted(marks), f"{text}: wrong order", marks)
