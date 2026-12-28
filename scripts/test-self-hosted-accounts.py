#!/usr/bin/env python3
"""A company runs its own Silicon Accounts and points Ting at it with one CLI setting.

Runs the real `ting` and `ting-server` against local stand-ins for Silicon Accounts. No real
credentials, and nothing leaves this computer. It needs an empty Postgres in DATABASE_URL:

    bash deploy/pods/with-postgres.sh python3 scripts/test-self-hosted-accounts.py
"""
import base64
import http.server
import json
import os
import pathlib
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[1]
TARGET = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "debug"
SECRET = "company-app-secret"
ALICE = {"uuid": "00000000-0000-4000-8000-000000000001", "id": "c:alice", "kind": "carbon", "status": "active"}


def later(hours=1):
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + hours * 3600))


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


class Accounts:
    """The parts of Silicon Accounts that Ting calls. Its sign-in page is on another address."""

    def __init__(self, port=0):
        self.requests = []
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def answer(self, value, status=200, headers=()):
                body = json.dumps(value).encode()
                self.send_response(status)
                for name, content in (("Content-Type", "application/json"), ("Content-Length", str(len(body))), *headers):
                    self.send_header(name, content)
                self.end_headers()
                self.wfile.write(body)

            def handle_request(self):
                raw = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode()
                url = urllib.parse.urlsplit(self.path)
                outer.requests.append((self.command, url.path, raw))
                if url.path == "/.well-known/openid-configuration":
                    return self.answer({"issuer": outer.page, "authorization_endpoint": f"{outer.page}/authorize",
                                        "token_endpoint": f"{outer.url}/v1/oauth/token"})
                if url.path == "/authorize":  # A person who is already signed in.
                    sent = dict(urllib.parse.parse_qsl(url.query))
                    back = urllib.parse.urlencode({"code": "code_" + os.urandom(8).hex(), "state": sent["state"]})
                    return self.answer({}, 302, [("Location", f"{sent['redirect_uri']}?{back}")])
                expected = "Basic " + base64.b64encode(f"ting:{SECRET}".encode()).decode()
                if self.headers.get("Authorization") != expected:
                    return self.answer({"error": "invalid_client"}, 401)
                if url.path == "/v1/oauth/token":
                    return self.answer({"account": ALICE, "refresh_token": "sar_" + os.urandom(8).hex(), "refresh_token_expires_at": later()})
                if url.path == "/v1/oauth/introspect":
                    return self.answer({"active": True, "iss": outer.page, "sub": ALICE["uuid"], "aud": "ting", "kind": "carbon",
                                        "token_type": "refresh_token", "exp": int(time.time()) + 3600, "id": "c:alice"})
                if url.path == "/v1/oauth/revoke":
                    return self.answer({})
                if url.path == "/v1/proofs/verify":
                    user = json.loads(raw)["proof_token"] == "sap_user"
                    return self.answer({"valid": True, "kind": "user_verification" if user else "app_verification", "user": ALICE,
                                        "issuing_app": {"app_id": "demo"}, "receiving_app": {"app_id": "ting"}, "expires_at": later(),
                                        "scopes": ["types.manage", "tings.send", "subscriptions.register"]})
                if url.path.startswith("/v1/accounts/"):
                    return self.answer(ALICE)
                return self.answer({}, 404)

            do_GET = do_POST = handle_request

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        self.page = f"http://localhost:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()


class Ting:
    """One computer: its saved settings, its Ting server and its `ting` command."""

    def __init__(self, home, port=None, pages=None):
        self.home = pathlib.Path(home)
        self.port = port or free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.env = {key: value for key, value in os.environ.items() if not key.startswith(("TING_", "SILICON_"))}
        self.env |= {"SILICON_HOME": str(home), "SILICON_TING_BACKEND_URL": self.url}
        if pages:
            self.env["SILICON_TING_URL"] = pages
        self.process = None

    def cli(self, *args, ok=True, env=None):
        done = subprocess.run([TARGET / "ting", "--json", *args], env=self.env | (env or {}), capture_output=True, text=True, timeout=40)
        assert (done.returncode == 0) == ok, (args, done.stdout, done.stderr)
        return json.loads(done.stdout if ok else done.stderr)

    def start(self, *flags):
        self.stop()
        env = self.env | {"TING_BIND": f"127.0.0.1:{self.port}", "TING_DRAIN_SECONDS": "0",
                          "TING_ENCRYPTION_KEY": "00" * 32, "TING_ACCOUNTS_APP_SECRET": SECRET, "RUST_LOG": "info"}
        subprocess.run([TARGET / "ting-server", "migrate"], env=env, stdout=subprocess.DEVNULL, check=True)
        self.process = subprocess.Popen([TARGET / "ting-server", *flags], env=env, stdout=subprocess.DEVNULL)
        for _ in range(100):
            try:
                return urllib.request.urlopen(f"{self.url}/healthz", timeout=2).read()
            except OSError:
                time.sleep(0.1)
        raise AssertionError("ting-server did not start")

    def stop(self):
        if self.process:
            self.process.terminate()
            self.process.wait(10)
            self.process = None


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_):
        return None


def location(url, cookie=None):
    request = urllib.request.Request(url, headers={"Cookie": cookie} if cookie else {})
    try:
        urllib.request.build_opener(NoRedirect).open(request, timeout=10)
    except urllib.error.HTTPError as answer:
        return answer.headers["Location"], answer.headers.get_all("Set-Cookie") or []
    raise AssertionError("expected a redirect")


def main():
    subprocess.run(["cargo", "build", "--locked", "-p", "silicon-ting-cli", "-p", "silicon-ting-server"], cwd=ROOT, check=True)
    company, other = Accounts(), Accounts()
    with tempfile.TemporaryDirectory() as home:
        ting = Ting(home)
        try:
            assert ting.cli("accounts")["accounts_backend_url"] == "https://backend.accounts.teamofsilicons.com"

            # The one setting. Both the server and the command read it.
            saved = ting.cli("config", "set", "accounts-backend-url", company.url)
            assert (saved["url"], saved["source"]) == (company.url, "saved")
            ting.start()
            info = json.load(urllib.request.urlopen(f"{ting.url}/v1/accounts"))
            assert info["accounts_backend_url"] == ting.cli("accounts")["accounts_backend_url"] == company.url
            print("ok  one saved setting moves the server and the command")

            assert ting.cli("login", "slt_company")["id"] == "c:alice"
            assert ting.cli("login", "status")["authenticated"] is True
            print("ok  CLI sign-in with a token from the company's Accounts")

            page, cookies = location(f"{ting.url}/v1/session/login?next=/preferences")
            assert page.startswith(f"{company.page}/authorize?") and "code_challenge=" in page
            back, _ = location(page)
            assert back.startswith(f"{ting.url}/v1/session/callback?")
            done, cookies = location(back, cookies[0].split(";")[0])
            assert done == "https://ting.teamofsilicons.com/preferences" and cookies[0].startswith("ting_session=ting_")
            print("ok  browser sign-in opens the page that Accounts publishes")

            token = ting.home / "token"
            request = ting.home / "request.json"
            token.write_text("sap_app")
            ting.cli("types", "register", "--app", "demo", "--type", "demo.done", "--description", "Done", "--schema", "{}", "--app-token-file", str(token))
            token.write_text("sap_user")
            ting.cli("subscriptions", "register", "--app", "demo", "--write-request", str(request))
            ting.cli("subscriptions", "register", "--request-file", str(request), "--app-token-file", str(token))
            request.unlink()
            token.write_text("sap_app")
            ting.cli("send", "--type", "demo.done", "--for", "c:alice", "--key", "one", "--data", "{}", "--write-request", str(request))
            sent = ting.cli("send", "--request-file", str(request), "--app-token-file", str(token))
            assert [item["id"] for item in ting.cli("inbox", "list")["items"]] == [sent["id"]]
            print("ok  an app sends through it and the ting arrives")

            # Another Accounts: nothing issued by the first one may reach it.
            flag = ("--accounts-backend-url", other.url)
            assert ting.cli("login", "status", *flag, ok=False)["error"]["code"] == "session_accounts_mismatch"
            env = {"SILICON_ACCOUNTS_BACKEND_URL": other.url}
            for command in (("login", "slt_company_2"), ("send", "--request-file", str(request), "--app-token-file", str(token))):
                assert ting.cli(*command, ok=False, env=env)["error"]["code"] == "accounts_mismatch"
            assert not any("slt_company_2" in raw for _, _, raw in company.requests)
            session = json.loads((ting.home / ".ting/session.json").read_text())["token"]
            ting.start(*flag)
            asked = urllib.request.Request(f"{ting.url}/v1/me", headers={"Authorization": f"Bearer {session}"})
            try:
                raise AssertionError(urllib.request.urlopen(asked))
            except urllib.error.HTTPError as refused:
                assert refused.code == 401
            assert other.requests == [], other.requests
            print("ok  another Accounts receives no token from the first one")

            ting.start()
            assert ting.cli("login", "status")["authenticated"] is True
            assert len(ting.cli("inbox", "list")["items"]) == 1
            print("ok  changing back restores the sign-in and the inbox")

            assert ting.cli("config", "set", "accounts-backend-url", "http://accounts.example.com", ok=False)["error"]["code"] == "invalid_input"
            old = subprocess.run([TARGET / "ting-server"], env=ting.env | {"TING_ACCOUNTS_URL": company.url}, capture_output=True, text=True, timeout=10)
            assert old.returncode and "SILICON_ACCOUNTS_BACKEND_URL" in old.stderr, old
            assert ting.cli("config", "unset", "accounts-backend-url")["source"] == "default"
            print("ok  plain HTTP and removed names are refused, and unset returns to the default")
        finally:
            ting.stop()


if __name__ == "__main__":
    main()
