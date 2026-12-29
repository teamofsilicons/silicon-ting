"""Stand-ins for Silicon Accounts and Silicon Apps, with made-up people. They speak HTTPS with a throwaway certificate.

Tokens say themselves what they stand for (ting_test.py makes them), so nothing has to be prepared here:
a `wait` inside a token makes the answer slow, /_down makes everything fail for a while, and /_sign_out ends
all sign-ins of a person at Accounts, which says so in its feed of sign-outs.
"""
import base64
import itertools
import json
import queue
import socket
import ssl
import subprocess
import threading
import time
import urllib.parse
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from ting_test import AUTHORS, PEOPLE, uid

# The last two are what the server with SQLite calls.
HOSTS = ["backend.accounts.teamofsilicons.com", "backend.apps.teamofsilicons.com", "accounts.teamofsilicons.com", "apps.teamofsilicons.com"]
BASIC = "Basic " + base64.b64encode(b"ting:made-up-app-secret").decode()
used, ended, seen, issued, feeds = set(), set(), {}, {}, []
numbers = itertools.count(1)
down = threading.Event()
lock = threading.Lock()


def read(token, prefix):
    """What a made-up token says, or None if it is not one of ours."""
    try:
        text = token.removeprefix(prefix)
        return json.loads(base64.urlsafe_b64decode(text + "=" * (-len(text) % 4)))
    except ValueError:
        return None


def soon(minutes=60):
    return (datetime.now(timezone.utc) + timedelta(minutes=minutes)).isoformat().replace("+00:00", "Z")


def account(handle):
    return {"uuid": uid(handle), "id": handle, "kind": "silicon" if handle.startswith("si:") else "carbon",
            "status": "disabled" if handle == "c:gone" else "active"}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def answer(self, status, value):
        data = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def sign_outs(self):
        """The feed: it stays open until Accounts is down or the caller goes away."""
        mine = queue.Queue()
        with lock:
            feeds.append(mine)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        event = f"event: reset\ndata: {{}}\nid: {next(numbers)}\n\nevent: ready\ndata: {{}}\n\n"
        try:
            while not down.is_set():
                self.wfile.write(event.encode())
                try:
                    event = mine.get(timeout=1)
                except queue.Empty:
                    event = ": heartbeat\n\n"
        finally:
            with lock:
                feeds.remove(mine)

    def handle_any(self):
        url = urllib.parse.urlsplit(self.path)
        raw = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode()
        path, method = url.path, self.command
        if path == "/_down":
            down.set() if raw == "yes" else down.clear()
            return self.answer(200, {})
        if path == "/_sign_out":
            with lock:
                ended.update(issued.get(raw, ()))
                for feed in feeds:
                    feed.put(f'event: signed_out\ndata: {{"account_uuid":"{uid(raw)}"}}\nid: {next(numbers)}\n\n')
            return self.answer(200, {})
        if path == "/_seen":
            with lock:
                return self.answer(200, seen)
        with lock:
            name = f"{method} {path.rsplit('/', 1)[0] + '/{id}' if path.startswith('/v1/accounts/') else path}"
            seen[name] = seen.get(name, 0) + 1
        if down.is_set():
            return self.answer(503, {"error": "unavailable"})
        if path == "/.well-known/openid-configuration":
            return self.answer(200, {"issuer": "https://accounts.teamofsilicons.com",
                                     "authorization_endpoint": "https://accounts.teamofsilicons.com/authorize"})
        # Silicon Apps, which needs no sign-in
        if path == "/v1/apps":
            query = dict(urllib.parse.parse_qsl(url.query))
            rows = [{"app_id": app, "name": app.title(), "authors": [{"uuid": uid(p)} for p in people]} for app, people in AUTHORS.items()]
            start = int(query.get("offset", 0))
            return self.answer(200, {"items": rows[start:start + 2], "total": len(rows)})
        if path.startswith("/v1/apps/") and path.endswith("/authors"):
            people = AUTHORS.get(path.split("/")[3])
            return self.answer(200, {"items": [{"uuid": uid(p)} for p in people]}) if people else self.answer(404, {})
        # Silicon Accounts
        if self.headers.get("Authorization") != BASIC:
            return self.answer(401, {"error": "invalid_client"})
        if path.startswith("/v1/accounts/"):
            wanted = urllib.parse.unquote(path.rsplit("/", 1)[1])
            found = [p for p in PEOPLE if wanted in (p, uid(p))]
            return self.answer(200, account(found[0])) if found else self.answer(404, {"error": "not_found"})
        if path == "/v1/proofs/verify":
            token = json.loads(raw)["proof_token"]
            claims = read(token, "sap_")
            if not claims:
                return self.answer(200, {"valid": False})
            time.sleep(claims.get("wait", 0))
            value = {"valid": True, "kind": "user_verification" if claims.get("user") else "app_verification",
                     "issuing_app": {"app_id": claims["app"]}, "receiving_app": {"app_id": claims.get("to", "ting")},
                     "scopes": claims["scopes"], "expires_at": soon(claims.get("minutes", 10))}
            if claims.get("user"):
                value["user"] = account(claims["user"])
            return self.answer(200, value)
        if path == "/v1/events/stream":
            return self.sign_outs()
        if path == "/v1/events/ack":
            return self.answer(200, {})
        form = dict(urllib.parse.parse_qsl(raw))
        if path == "/v1/oauth/token":
            token = form.get("slt") or form.get("code") or ""
            claims = read(token, "slt_")
            with lock:
                fresh = token not in used
                used.add(token)
            if not claims or not fresh:
                return self.answer(400, {"error": "invalid_grant"})
            time.sleep(claims.get("wait", 0))
            text = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=")
            with lock:
                issued.setdefault(claims["user"], set()).add("sar_" + text)
            return self.answer(200, {"account": account(claims["user"]), "refresh_token": "sar_" + text,
                                     "refresh_token_expires_at": soon(claims.get("minutes", 60 * 24))})
        claims = read(form.get("token", ""), "sar_") or {}
        if path == "/v1/oauth/introspect":
            with lock:
                active = form["token"] not in ended
            who = account(claims["user"])
            return self.answer(200, {"active": active, "sub": who["uuid"], "aud": "ting", "kind": who["kind"], "id": who["id"],
                                     "token_type": "refresh_token", "exp": int(time.time()) + 3600} if active else {"active": False})
        if path == "/v1/oauth/revoke":
            with lock:
                ended.add(form["token"])
            return self.answer(200, {})
        return self.answer(404, {"error": "not_found"})

    do_GET = do_POST = do_PUT = handle_any


class Server(ThreadingHTTPServer):
    request_queue_size = 256
    daemon_threads = True

    def finish_request(self, request, address):
        # The TLS greeting happens in the request's own thread, so a slow caller stops nobody else.
        with tls.wrap_socket(request, server_side=True) as secure:
            self.RequestHandlerClass(secure, address, self)

    def handle_error(self, *_):
        pass


def certificate():
    names = ",".join(f"DNS:{host}" for host in HOSTS)
    run = lambda *args: subprocess.run(["openssl", *args], check=True, capture_output=True)
    run("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "2", "-subj", "/CN=Ting test CA",
        "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-keyout", "/tmp/ca.key", "-out", "/certs/ca.pem")
    run("req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-subj", "/CN=stand-in", "-keyout", "/tmp/s.key", "-out", "/tmp/s.csr")
    with open("/tmp/ext", "w") as f:
        f.write(f"subjectAltName={names}\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n"
                "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n")
    run("x509", "-req", "-in", "/tmp/s.csr", "-CA", "/certs/ca.pem", "-CAkey", "/tmp/ca.key", "-days", "2", "-extfile", "/tmp/ext", "-out", "/tmp/s.pem")


certificate()
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain("/tmp/s.pem", "/tmp/s.key")
server = Server(("", 443), Handler)
print("ready", flush=True)
server.serve_forever()
