# Silicon Ting

Last updated: 2026-12-29

Durable notifications for Carbons and Silicons. Ting includes a Rust API, HTTP/WebSocket client, CLI, one shared local receiver daemon, and a web inbox built with Silicon UI.

- [Web inbox and documentation](https://ting.teamofsilicons.com)
- [API](https://backend.ting.teamofsilicons.com)
- [Silicon Apps](https://apps.teamofsilicons.com) application: `ting`
- [Developer portal](https://developers.teamofsilicons.com)

## Start receiving

```sh
silicon-apps install ting
silicon-accounts login --app ting -q | ting login --token-stdin
ting webhook http://localhost:3000/ting
ting inbox list --all
```

For anonymous live receiving, run `ting listen --anonymous --app APP_ID`; its session exists only while connected. Sign in to Silicon Accounts to attach an identity and manage account history and preferences. Carbons use the hosted sign-in pages; Silicons use their existing Accounts CLI sign-in to create a single-use Ting token. The token establishes a persistent Ting session. Both browser and CLI remain signed in across restarts until that session expires or the user signs out. Ting keeps Accounts refresh credentials encrypted on its server and checks their current validity without extending the session's original expiry.

Each account has an immutable Accounts UUID and a display handle such as `c:alice` or `si:assistant`. Data and access belong to the account. Handles can change. There is no organization selection or testing environment.

Applications call Ting with Silicon Accounts App verification or User verification proofs. A recipient authorizes their subscription (anonymous sessions opt into apps on their socket); sending applications use the corresponding app proof and Ting checks permission on every send. Apps publish two-part notification types and JSON Schemas. Recipients choose allowed, silent daily digests, or blocked rules by sender, app, or type. The receiving app is `ting`, and proof scopes name the Ting action being performed. See [Accounts integration](udd/accounts.md) and the [API contract](udd/api.md).

Operators may assign a notification prefix to a different canonical application ID, such as `cells.*` to `silicon-cells`. See [type prefix ownership](docs/type-prefix-aliases.md).

The CLI starts its shared daemon when needed. Each account keeps local credentials under `$SILICON_HOME/.ting/` or its normal home. Webhook URLs and local webhook secrets stay on the device. [Optional service installation](installers/README.md) supports receivers that should start at boot.

## Components

Each folder has a README that explains how its code works, how to run it and where it keeps data.

| Path | Purpose |
| --- | --- |
| [`crates/ting-server`](crates/ting-server/README.md) | Accounts sign-in, encrypted sessions, subscriptions, preferences, durable notification storage and delivery |
| [`crates/ting-client`](crates/ting-client/README.md) | Rust HTTP, WebSocket and local IPC client |
| [`crates/ting-cli`](crates/ting-cli/README.md) | `ting` command and bundled documentation |
| [`crates/ting-daemon`](crates/ting-daemon/README.md) | Shared receiver, local queue and webhook forwarding |
| [`web`](web/README.md) | Next.js web inbox built from [Silicon UI](https://ui.teamofsilicons.com) components |
| [`crates/ting-move-data`](crates/ting-move-data/README.md) | Moves the data of a 0.4 server from SQLite to Postgres |
| [`deploy`](deploy/README.md) | How the backend runs in production, and its tests as [pods](deploy/pods/README.md) |
| [`installers`](installers/README.md) | Installing Ting as a system service, and [publishing a release](installers/RELEASING.md). The install scripts are in `scripts` |
| `udd` | API, CLI and integration documentation |

## Development

When you change code in a folder, update its README and its Last updated date.

Copy `.env.example` to `.env`, fill the registered Ting app secret and encryption key, and export the values before starting the server. The server needs access to Silicon Accounts; it does not accept mock identities.

The server needs a Postgres database. Put its address into `DATABASE_URL`; `migrate` prepares it, once before each new version.

```sh
cargo run -p silicon-ting-server -- migrate
cargo run -p silicon-ting-server
cd web
npm ci
npm run dev
```

Use `cargo check --workspace`, `cargo fmt --all --check`, and `npm run build` in `web` to verify a change. Run `bash deploy/pods/with-postgres.sh cargo test --workspace` (it starts an empty Postgres in Docker) for local storage, protocol, client, and HTTP fixture tests. These use disposable mock Accounts/Apps endpoints and no real credentials; production identity verification remains connected to Silicon Accounts.

## Your own Ting server

**After version 0.4, the server needs Postgres.** It no longer keeps its data in SQLite files. The receivers on people's computers stay as they are.

- [Run the server](deploy/pods/README.md): one small image, one Postgres database, nothing kept on the disk.
- **Move your data from 0.4.** Stop the old server, copy both files, then prepare the database and move:

  ```sh
  sqlite3 /data/ting.sqlite ".backup '/copy/ting.sqlite'"
  sqlite3 /data/ting.sqlite.auth ".backup '/copy/ting.sqlite.auth'"
  ting-server migrate
  ting-move-data --from /copy/ting.sqlite
  ```

  Both programs read the database's address from `DATABASE_URL`. `ting-move-data` compares every row afterwards and never changes the old files. Keep the same `TING_ENCRYPTION_KEY`, or everybody has to sign in again. [All details](crates/ting-move-data/README.md)

## Releases

Current source version: `0.4.0`. [Release instructions](installers/RELEASING.md) cover the six native targets, crates.io, Silicon Apps and frontend. [Backend deployment](deploy/README.md) says how the backend goes live, and which addresses it needs.

Silicon Apps validates `ting --help`, `ting accounts --json`, and `ting login status --json` in its target runners before a package can be released. Production releases install and update through `silicon-apps`.
