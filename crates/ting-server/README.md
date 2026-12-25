# Ting server

Last updated: 2026-12-26

`ting-server` is Ting's backend: one Rust program (axum) with two SQLite files. The `ting` command, the local daemon, the website and other apps' servers call it. It calls Silicon Accounts to check people and apps, and Silicon Apps to find out who may manage an app. How the whole product fits together is in [understanding.md](../../udd/understanding.md).

## How it works

`src/main.rs` reads the settings, opens the databases, starts three repeating jobs and serves the requests:

| Job | Every | Does |
| --- | --- | --- |
| Digests | second | Queues the silent notifications whose daily time has come |
| Sign-outs | 30 seconds | Tells Accounts again about sign-outs it has not confirmed |
| Cleaning | hour | Deletes notifications that are past their keeping time |

A request goes through these steps:

1. `request_id` in `main.rs` refuses browsers from an address that is not allowed and gives every answer a `Ting-Request-Id`.
2. `http` in `main.rs` picks the route. `validation.rs` refuses unknown fields and bodies that are too large.
3. `auth.rs` asks Accounts who is calling. People and Silicons send a Ting session (`ting_…`, or the browser cookie). Apps send a proof from Accounts (`sap_…`) that is meant for Ting and names the action.
4. `store.rs` does the work in one database transaction.

Sending is `POST /v1/tings`, handled by `Store::send`:

1. The app must own the notification type, and `data` must match the type's JSON Schema.
2. The recipient must have subscribed to the app.
3. The recipient's preferences decide: `allowed` is delivered now, `silent` waits for the daily digest, `blocked` is not stored. The strictest rule for the app, type or sender wins.
4. The answer is saved with the request's `key` for 14 days, so sending the same request again gives the same answer and no second notification.

`ws.rs` runs the live connections at `/v1/ws`. It checks for new notifications every second and right after a change, checks each sign-in again every 30 seconds, and drops a connection that misses a ping, sent every 5 seconds.

`namespaces.rs` lets an operator give a type prefix to another app ([details](../../docs/type-prefix-aliases.md)). `migration.rs` keeps the records from before Silicon Accounts in `legacy_*` tables.

## Main addresses

There is no OpenAPI file. [api.md](../../udd/api.md) is the full contract.

| Address | Does |
| --- | --- |
| `GET /healthz` | Says that the server runs, and its version |
| `GET /v1/accounts` | Public facts for clients, such as the app ID and documentation address |
| `GET /v1/session/login`, `GET /v1/session/callback` | Browser sign-in through Accounts |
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
cp .env.example .env    # then fill in the app secret and the encryption key
set -a; . ./.env; set +a
cargo run -p silicon-ting-server
```

```sh
cargo test -p silicon-ting-server
python3 scripts/test-prefix-aliases.py
```

The tests start their own stand-ins for Accounts and Apps and need no real secrets. The second command also uses the real `ting` program.

## Settings and addresses

All settings are environment variables, read in `Config::env` in `src/main.rs`. The default addresses are there too.

| Setting | Does |
| --- | --- |
| `TING_BIND` | Where to listen. Default `127.0.0.1:8080` |
| `TING_DATABASE_PATH` | The main database file. Default `ting.sqlite` |
| `TING_PUBLIC_ORIGIN` | Required. This server's own public address, used for the sign-in return address |
| `TING_FRONTEND_ORIGIN` | The website's address. It must be exactly what the browser shows, `http://127.0.0.1:3000` with `npm run dev` |
| `TING_BROWSER_ORIGINS` | Other websites that may call this server from a browser, separated by commas |
| `TING_DOCS_URL` | Required. The documentation address given to clients |
| `TING_ACCOUNTS_URL`, `TING_APPS_URL` | Silicon Accounts and Silicon Apps |
| `TING_ACCOUNTS_APP_SECRET` | Required secret. Proves to Accounts that this is Ting |
| `TING_ACCOUNTS_WEBHOOK_SECRET` | Secret that checks events from Accounts |
| `TING_ENCRYPTION_KEY` | Required secret: 32 random bytes as 64 hexadecimal characters |
| `TING_TYPE_PREFIX_ALIASES` | Type prefixes given to another app, as JSON |
| `RUST_LOG` | How much to log, for example `info` |

## Where data is kept

- The main database holds notifications, types, subscriptions, preferences and deliveries.
- The same name with `.auth` added holds sign-ins, encrypted with `TING_ENCRYPTION_KEY`. Without that key everybody must sign in again.

Notifications are kept for three months, or one month when they are read or were delivered silently. Silent ones that are still waiting stay until they are delivered.

## Things that surprise people

- Run one server per database. The order of writes is kept by a lock inside the program.
- Nearly every request asks Accounts. When Accounts is down, people get "retry shortly" and stay signed in.
- A blocked notification gets status 202 with `"status":"blocked"`, not an error.
- Events from Accounts are checked and accepted, but change nothing, because each request asks Accounts anyway.
- An app proves itself with a proof, never with its secret, and it needs a proof with the right scope for each kind of action.
