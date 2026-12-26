# Backend deployment

Last updated: 2026-12-26

> This is the server that runs today, with SQLite. The backend in this branch needs Postgres and runs as [pods](pods/README.md), so do not install it with the files on this page.

Everything that puts the [Ting server](../crates/ting-server/README.md) on its AWS computer: the setup of that computer, the web gateway in front, the installer with rollback, and the backups. People with AWS access run it by hand. A merge to `main` does not deploy the backend.

| File | Does |
| --- | --- |
| `stack.yaml` | Describes the AWS parts: one ARM64 computer, its fixed address, the runtime secret and the storage for backups |
| `github-release.py` | The normal way to deploy: installs a backend archive that GitHub built |
| `deploy.py` | The other way: installs a server and a Caddy that you built yourself |
| `install.sh` | Runs on the server. Takes a snapshot of the databases, switches the version, checks it, and goes back if the check fails |
| `Caddyfile`, `caddy.service` | The web gateway for the backend's address. It handles HTTPS and passes everything to the server on port 8080. Pages never go through here |
| `ting-server.service` | Runs the server as the user `ting` and restarts it after a crash |
| `backup.py`, `ting-backup.*` | The hourly backup |

On the server, the databases are in `/var/lib/ting`, the versions in `/opt/ting/releases`, and the settings in `/etc/ting/runtime.env`.

## Things that surprise people

- The installer writes `/etc/ting/runtime.env` from the runtime secret. A change to the secret works only after the next installation, and changes made by hand on the server are lost.
- When a new version fails its check, the databases also go back to the snapshot. Anything that arrived in between is kept only in the snapshot's `failed/` folder.
- Backups are deleted after 7 days.
- A backup of the sign-ins is useless without the encryption key from the runtime secret.
- There is no SSH. Commands reach the server through AWS SSM.

To check the gateway file after a change, run `caddy validate --config deploy/Caddyfile --adapter caddyfile`.

## Deploy a version

The backend workflow builds the ARM64 server inside Amazon Linux 2023, matching production's glibc. It separately builds the official Caddy commit and Go version pinned in `caddy-build.json`. The archive includes source provenance, licenses, configuration, services and SHA256SUMS.

Commit the release source, then push its backend tag:

```sh
release_commit=$(git rev-parse HEAD)
git push origin HEAD:main "HEAD:refs/tags/server-$release_commit"
```

After `.github/workflows/backend.yml` succeeds:

```sh
python3 deploy/github-release.py "$release_commit"
```

The deploy script resolves the existing `silicon-ting-production` CloudFormation stack in `us-east-1`, then uses SSM to download the archive on the host. It verifies SHA-256 and the embedded source commit before installation. The installer takes a deployment lock and loads runtime configuration from Secrets Manager at `silicon-ting/production/runtime`. Before switching releases, the installer stops the server and backup timer, snapshots each SQLite database and verifies its integrity. Snapshots stay in `/var/lib/ting/pre-accounts-<release>-…/` with private permissions. Failed health checks restore the previous databases, binary, runtime configuration, gateway and service files; the failed database files and sidecars are retained in the snapshot directory's `failed/` folder.

## Accounts migration

Configure the Ting app secret and Accounts webhook secret. Addresses need no settings in production, because the defaults are ours; see [Addresses](#addresses). Preserve the existing encryption key and storage path. Take a consistent backup before changing the backend. The previous identity system has no trusted immutable mapping to Silicon Accounts UUIDs. Its notification history, receipts and grants remain in `legacy_*` archive tables, while new account data uses UUIDs. Those historical notifications are preserved but not automatically exposed to matching display handles. Rebinding history requires an authoritative identity migration map; ordinary sign-in cannot claim it.

Register the callback `https://backend.ting.teamofsilicons.com/v1/session/callback`. Set the webhook to `https://backend.ting.teamofsilicons.com/v1/accounts/webhook`. Deploy the backend before the frontend so both use the same sign-in contract. See [Accounts integration](../udd/accounts.md).

## Addresses

| Address | Runs on | Serves |
| --- | --- | --- |
| `ting.teamofsilicons.com` | Vercel | Pages, installers and documentation, from `web` |
| `backend.ting.teamofsilicons.com` | This stack | `/v1` and `/healthz`, and nothing else |

The server chooses each address from its flag, its environment variable, the saved setting (`ting config set`), then the default:

| Flag and saved setting | Environment | Default |
| --- | --- | --- |
| `ting-backend-url` | `SILICON_TING_BACKEND_URL` | `https://backend.ting.teamofsilicons.com` |
| `ting-url` | `SILICON_TING_URL` | `https://ting.teamofsilicons.com` |
| `accounts-backend-url` | `SILICON_ACCOUNTS_BACKEND_URL` | `https://backend.accounts.teamofsilicons.com` |
| `apps-backend-url` | `SILICON_APPS_BACKEND_URL` | `https://backend.apps.teamofsilicons.com` |

`TING_PUBLIC_ORIGIN`, `TING_FRONTEND_ORIGIN`, `TING_DOCS_URL`, `TING_ACCOUNTS_URL` and `TING_APPS_URL` are gone. The server refuses to start while one is set, so remove them from the runtime secret before deploying. See [running your own Accounts](../udd/accounts.md#your-own-silicon-accounts).

The site is a Next.js server app. Its Vercel project needs `web` as the Root Directory and the `ting.teamofsilicons.com` domain; it reads `SILICON_TING_BACKEND_URL`, `SILICON_TING_URL`, `SILICON_APPS_URL` and `SILICON_DEVELOPERS_URL` when it runs, all optional.

## Browser origins

`TING_BROWSER_ORIGINS` lists trusted browser app origins separated by commas. The public and frontend origins remain allowed. Use exact HTTPS origins; loopback HTTP is accepted for local development. Wildcards and URL paths are refused.

The allowlist governs HTTP, WebSocket upgrades and cookie-authenticated mutations. Browser requests use `credentials: "include"`, and sockets connect to the backend, which issued the Ting cookie. Each account signs in to Ting separately.

## Backups

The existing systemd backup timer takes SQLite online snapshots and writes them to the stack's S3 artifact bucket. Back up the database and encrypted session store together with the preserved runtime encryption key. Do not include runtime secrets in build archives or release receipts.

## Notification prefix ownership

Set `TING_TYPE_PREFIX_ALIASES` in the existing runtime secret before enabling an alias. For Silicon Cells its JSON value is `{"cells":"silicon-cells"}`. This setting requires the backend version that implements aliases; it does not change Accounts credentials or the registered app ID. Stop every alias-unaware backend process before starting the new version so it validates and durably claims the prefix. Registration, proofs, subscriptions and app preferences still use `silicon-cells`.

Startup refuses an alias when the SQLite registry, registered types, or current notification history record another owner. Once claimed, removing or reassigning an alias also refuses startup. Retain the setting across deploys and recovery; a rollback must preserve both the compatible binary and the database/runtime configuration pair. Never delete namespace rows or rewrite app identity to force a deployment through. [Compatibility and checks](../docs/type-prefix-aliases.md) describe the exact contract.
