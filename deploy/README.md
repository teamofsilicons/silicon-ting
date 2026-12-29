# Backend deployment

Last updated: 2026-12-29

The [Ting server](../crates/ting-server/README.md) runs as [pods](pods/README.md): copies of one image that share one Postgres database.

1. A push to `staging` builds the image, tests it with `pods/test.sh` and stores it.
2. A merge from `staging` to `main` releases that same image to production, and goes back to the last good version if it causes trouble.

The shared steps, and how to go back to an earlier version, are in [silicon-infrastructure](https://github.com/teamofsilicons/silicon-infrastructure/blob/main/DEPLOYS.md).

| File | Does |
| --- | --- |
| `pod.yaml` | Says what the infrastructure has to provide: settings, secrets, size, number of copies |
| [`pods/`](pods/README.md) | The tests of a finished image, and how several copies work together |
| Everything else | Installs the server up to 0.4.0, with SQLite, on one AWS computer. Don't use it for this version, which needs Postgres and `ting-server migrate`. [The guide for 0.4.0](https://github.com/teamofsilicons/silicon-ting/blob/v0.4.0/deploy/README.md) |

## Sign-in

Register the callback `https://backend.ting.teamofsilicons.com/v1/session/callback` at Accounts. Set the webhook to `https://backend.ting.teamofsilicons.com/v1/accounts/webhook`. When the sign-in changes, deploy the backend before the website, so both use the same one. See [Accounts integration](../udd/accounts.md).

## Addresses

| Address | Runs on | Serves |
| --- | --- | --- |
| `ting.teamofsilicons.com` | Vercel | Pages, installers and documentation, from `web` |
| `backend.ting.teamofsilicons.com` | Pods | `/v1`, `/health`, `/healthz` and `/readyz`, and nothing else |

The server chooses each address from its flag, its environment variable, the saved setting (`ting config set`), then the default:

| Flag and saved setting | Environment | Default |
| --- | --- | --- |
| `ting-backend-url` | `SILICON_TING_BACKEND_URL` | `https://backend.ting.teamofsilicons.com` |
| `ting-url` | `SILICON_TING_URL` | `https://ting.teamofsilicons.com` |
| `accounts-backend-url` | `SILICON_ACCOUNTS_BACKEND_URL` | `https://backend.accounts.teamofsilicons.com` |
| `apps-backend-url` | `SILICON_APPS_BACKEND_URL` | `https://backend.apps.teamofsilicons.com` |

`TING_PUBLIC_ORIGIN`, `TING_FRONTEND_ORIGIN`, `TING_DOCS_URL`, `TING_ACCOUNTS_URL` and `TING_APPS_URL` are gone. The server refuses to start while one is set. See [running your own Accounts](../udd/accounts.md#your-own-silicon-accounts).

The site is a Next.js server app. Its Vercel project needs `web` as the Root Directory and the `ting.teamofsilicons.com` domain; it reads `SILICON_TING_BACKEND_URL`, `SILICON_TING_URL`, `SILICON_APPS_URL` and `SILICON_DEVELOPERS_URL` when it runs, all optional.

## Browser origins

`TING_BROWSER_ORIGINS` lists trusted browser app origins separated by commas. The public and frontend origins remain allowed. Use exact HTTPS origins; loopback HTTP is accepted for local development. Wildcards and URL paths are refused.

The allowlist governs HTTP, WebSocket upgrades and cookie-authenticated mutations. Browser requests use `credentials: "include"`, and sockets connect to the backend, which issued the Ting cookie. Each account signs in to Ting separately.

## Notification prefix ownership

`TING_TYPE_PREFIX_ALIASES` gives a type prefix to another app. For Silicon Cells its value is `{"cells":"silicon-cells"}`. `migrate` and every copy need the same value. `migrate` claims the prefix, and refuses if the database says that another app owns it.

Once claimed, removing or reassigning an alias stops `migrate` and startup. Keep the setting across releases and when you restore a backup. Never delete namespace rows or rewrite app identity to force a deployment through. [Compatibility and checks](../docs/type-prefix-aliases.md) describe the exact contract.
