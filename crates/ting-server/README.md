# Ting server

Last updated: 2026-12-29

`ting-server` is Ting's backend: one Rust program (axum) that keeps everything in Postgres, so several copies of it can run at once. The `ting` command, the local daemon, the website and other apps' servers call it. It calls Silicon Accounts to check people and apps, and Silicon Apps to find out who may manage an app. How the whole product fits together is in [understanding.md](../../udd/understanding.md).

## How it works

The program has two commands. `ting-server migrate` creates or updates the tables; run it once before a new version starts. `ting-server serve` answers requests, and is what runs without a command. It never changes tables, and stops with a message if `migrate` is still needed.

`src/main.rs` reads the settings and serves the requests. Each copy also does this on a timer (`copies.rs`):

| Job | Every | Does |
| --- | --- | --- |
| Sign of life | 5 seconds | Renews this copy's row in `copies` |
| Lost copies | 5 seconds | Frees the live connections of a copy that has been silent for 15 seconds |
| Open work | 30 seconds | Finds notifications whose wake-up got lost |
| Digests | 5 seconds | Queues the silent notifications whose daily time has come |
| Sign-outs | 30 seconds | Tells Accounts again about sign-outs it has not confirmed |
| Cleaning | hour | Deletes notifications that are past their keeping time |

A request goes through these steps:

1. `request_id` in `main.rs` refuses browsers from an address that is not allowed and gives every answer a `Ting-Request-Id`.
2. `http` in `main.rs` picks the route. `validation.rs` refuses unknown fields and bodies that are too large.
3. `auth.rs` finds out who is calling. People and Silicons send a Ting session (`ting_…`, or the browser cookie), and [Accounts says whether that sign-in still counts](#is-somebody-still-signed-in). Apps send a proof from Accounts (`sap_…`) that is meant for Ting and names the action.
4. `store.rs` does the work in one database transaction. Nothing asks Accounts or Apps while a transaction is open.

Sending is `POST /v1/tings`, handled by `Store::send`:

1. The app must own the notification type, and `data` must match the type's JSON Schema.
2. The recipient must have subscribed to the app.
3. The recipient's preferences decide: `allowed` is delivered now, `silent` waits for the daily digest, `blocked` is not stored. The strictest rule for the app, type or sender wins.
4. The answer is saved with the request's `key` for 14 days, so sending the same request again gives the same answer and no second notification.

`ws.rs` runs the live connections at `/v1/ws`. It checks each sign-in again every 30 seconds, and drops a connection that misses a ping, sent every 5 seconds.

### Is somebody still signed in?

Each copy keeps a connection to Accounts, which tells it at once when somebody signs out or loses access. So a copy asks about a sign-in once and uses the answer for 30 minutes. While that connection is down, it uses an answer for 3 minutes, and a sign-out at Accounts takes that long at most. Signing out of Ting itself always counts at once.

This is the `TokenChecker` of the [Accounts client](https://crates.io/crates/silicon-accounts-client). Ting tells it `never_refreshes`, because it never exchanges the refresh token of a sign-in for a new one. Code that does must take that away. Proofs of apps are never remembered: Accounts is asked about each one.

### Several copies

A request can reach any copy, and a live connection stays with the copy that accepted it. They work together only through Postgres (`db.rs`):

- Whoever changes something about a recipient locks that recipient's row first. So notifications of one recipient keep their order, and different recipients never wait for each other.
- After a change, `NOTIFY` wakes the copies that hold the connections concerned. A lost wake-up costs at most 30 seconds.
- Messages that must not get lost, such as `paused`, are stored with the change that caused them and deleted once they are written to the connection.
- All times that copies compare come from the database's clock.

On SIGTERM or Ctrl-C a copy says "not ready" at `/readyz`, keeps serving for `TING_DRAIN_SECONDS`, finishes its requests and closes its live connections with code 1012. Clients then connect to another copy. That takes less than 25 seconds.

`namespaces.rs` lets an operator give a type prefix to another app ([details](../../docs/type-prefix-aliases.md)). Data from the time of SQLite is brought over by [`ting-move-data`](../ting-move-data).

## Main addresses

There is no OpenAPI file. [api.md](../../udd/api.md) is the full contract.

| Address | Does |
| --- | --- |
| `GET /healthz`, `GET /health` | Says that the server runs, and its version |
| `GET /readyz` | 200 if this copy reaches the database and is not stopping, otherwise 503 |
| `GET /v1/accounts` | Public facts for clients, such as the app ID and which Accounts this server uses |
| `GET /v1/session/login`, `GET /v1/session/callback` | Browser sign-in through Accounts. Each one gives the session cookie once, only to the browser that started it |
| `POST` or `DELETE /v1/session` | Sign in with a short-lived token, sign out |
| `GET /v1/me` | Who is signed in |
| `/v1/apps`, `/v1/apps/{app}/types` | Apps and their notification types. Reading the types is public |
| `/v1/subscriptions` | Which apps may notify you |
| `/v1/inbox` | Read notifications and mark them as read |
| `/v1/preferences`, `/v1/silent-schedule` | Delivery rules and the daily digest |
| `/v1/webhooks`, `/v1/sessions` | Your webhook registrations and live receivers. URLs of webhooks never reach the server |
| `POST /v1/tings`, `POST /v1/sent/query`, `POST /v1/sent/read` | For apps: send, and look at what was sent |
| `GET /v1/ws` | Live connection: `register`, `subscribe`, `watch_inbox`, `ack`, `unsubscribe`, `send` |
| `POST /v1/accounts/webhook` | Signed events from Accounts |

## Run and test

```sh
cp .env.example .env    # then fill in the database, the app secret and the encryption key
set -a; . ./.env; set +a
cargo run -p silicon-ting-server -- migrate
cargo run -p silicon-ting-server
```

```sh
bash deploy/pods/with-postgres.sh cargo test -p silicon-ting-server
bash deploy/pods/with-postgres.sh python3 scripts/test-prefix-aliases.py
bash deploy/pods/with-postgres.sh python3 scripts/test-self-hosted-accounts.py
```

`with-postgres.sh` starts a temporary Postgres with Docker. Each test makes a database of its own in the Postgres that `TING_TEST_DATABASE_URL` names. The tests start their own stand-ins for Accounts and Apps and need no real secrets. The two scripts also use the real `ting` program. The last one checks that one setting moves Ting to another Accounts.

## Settings and addresses

Every address comes from its flag, then its environment variable, then the setting saved with `ting config set`, then the default. The defaults are in [`endpoints.rs`](../ting-client/src/endpoints.rs). The server writes to its log which one it chose.

| Flag and saved setting | Environment variable | Address of |
| --- | --- | --- |
| `ting-backend-url` | `SILICON_TING_BACKEND_URL` | This server, used for the sign-in return address |
| `ting-url` | `SILICON_TING_URL` | The website. It must be exactly what the browser shows, `http://127.0.0.1:3000` with `npm run dev` |
| `accounts-backend-url` | `SILICON_ACCOUNTS_BACKEND_URL` | Silicon Accounts. A company with its own Accounts changes only this one |
| `apps-backend-url` | `SILICON_APPS_BACKEND_URL` | Silicon Apps |

The other settings are environment variables, read in `src/main.rs`. `migrate` needs only `DATABASE_URL`, and `TING_TYPE_PREFIX_ALIASES` if you use it:

| Setting | Does |
| --- | --- |
| `TING_BIND` | Where to listen. Default `127.0.0.1:8080` |
| `DATABASE_URL` | Required secret. The Postgres database, `postgres://user:password@host/name` |
| `TING_DATABASE_CONNECTIONS` | The most connections one copy opens. Default 5; one of them only listens for wake-ups |
| `TING_DRAIN_SECONDS` | How long a stopping copy keeps serving. 0 to 15, default 5 |
| `TING_BROWSER_ORIGINS` | Other websites that may call this server from a browser, separated by commas |
| `TING_ACCOUNTS_APP_SECRET` | Required secret. Proves to Accounts that this is Ting |
| `TING_ACCOUNTS_WEBHOOK_SECRET` | Secret that checks events from Accounts |
| `TING_ENCRYPTION_KEY` | Required secret: 32 random bytes as 64 hexadecimal characters |
| `TING_TYPE_PREFIX_ALIASES` | Type prefixes given to another app, as JSON |
| `RUST_LOG` | How much to log, for example `info` |

## Where data is kept

Everything is in Postgres; [`migrations`](migrations) says what each table is for. Sign-ins are encrypted with `TING_ENCRYPTION_KEY`. Without that key everybody must sign in again.

Notifications are kept for three months, or one month when they are read or were delivered silently. Silent ones that are still waiting stay until they are delivered.

## Things that surprise people

- The sign-in page is read from Accounts (`/.well-known/openid-configuration`), not from a setting.
- A sign-in works only with the Accounts it came from. After a change of Accounts people sign in again, and changing back makes the old sign-ins work.
- The server does not start while an old setting such as `TING_ACCOUNTS_URL` is still there. The message names the new one.
- All copies need the same settings, above all the same `TING_ENCRYPTION_KEY`.
- For its calls to Accounts and Apps, the server trusts the certificate authorities that browsers trust and those of its computer. `SSL_CERT_FILE` names others in place of the computer's.
- A connection pooler in front of Postgres must keep whole sessions, because `LISTEN` does not work in transaction mode.
- The server does not start while `TING_DATABASE_PATH` is still set, so that nobody continues with an empty database by accident.
- If the connection to Accounts breaks before an answer, Ting asks once more. It repeats the question about a sign-in also after a 502, 503 or 504. When Accounts is down, people whose sign-in was checked in the last 3 minutes go on. Others get "retry shortly" (503) and stay signed in.
- A blocked notification gets status 202 with `"status":"blocked"`, not an error.
- Events from Accounts are checked and accepted, but change nothing, because the copies hear of sign-outs [another way](#is-somebody-still-signed-in).
- An app proves itself with a proof, never with its secret, and it needs a proof with the right scope for each kind of action.
- The proof is checked before anybody named in the request is looked up. Accounts allows 600 lookups a minute for all of Ting, so nobody without a good proof may cause one, or learn from the answer who exists.
