# Ting browser workspace

Last updated: 2026-12-29

The website at `ting.teamofsilicons.com`: the inbox, apps, preferences, connections, settings and documentation. People use it in a browser. Its own server only builds the pages. All data comes from the [Ting server](../crates/ting-server/README.md).

Next.js (App Router) and TypeScript, built from [Silicon UI](https://ui.teamofsilicons.com) components. They come from the npm package `@teamofsilicons/silicon-ui`, and each one has its own import path, such as `@teamofsilicons/silicon-ui/button`. `app/layout.tsx` loads the package's design tokens (`styles.css`) first and `app/globals.css` after them, which sets Ting's own fonts.

`package.json` names one exact version of Silicon UI. To update it, read its [changelog](https://github.com/teamofsilicons/silicon-ui/blob/main/CHANGELOG.md), then run:

```sh
npm install --save-exact @teamofsilicons/silicon-ui@<version>
```

Keep `motion` in `package.json` on the range that the package asks for, so that only one copy is installed.

One component is still a copy: `components/ting/code-block/` (MIT; see the `LICENSE` in that folder). The package's Code block colours a URL in a shell command as a comment. Delete the folder and use the package's Code block once it has the fix.

Ting's own screens live in `components/ting/`, the routes in `app/`, and the framework-free API client, sign-in popup and helpers in `lib/`.

## How it works

1. `app/layout.tsx` puts `WorkspaceProvider` from `components/ting/workspace.tsx` around every page. It asks `GET /v1/me` who is signed in.
2. Each page in `app/` shows one screen from `components/ting/`. Screens load their lists with `lib/use-list.ts`, which calls the backend at its own address through `lib/api.ts`.
3. While somebody is signed in, `workspace.tsx` keeps a WebSocket to the backend, `/v1/ws`. A message on it means that something changed, and the inbox loads again. After a lost connection it tries again by itself.
4. Sign-in opens a small window with `lib/accounts-popup.ts`. If the browser blocks it, the whole page goes to sign-in and comes back.

## Run and test

```sh
npm ci
npm run dev
npm run typecheck
npm run build
npm start
```

`npm run dev` needs a Ting server on this computer, with `SILICON_TING_URL` set to the address that `dev` prints. Otherwise the server refuses the browser. There are no automatic browser tests; CI runs the build.

The development and build scripts disable Next.js telemetry before loading the framework, including in CI and production builds.

This site serves pages only. The browser calls the backend at its own address, for `/v1` and WebSockets, and the backend accepts the site's exact address (`SILICON_TING_URL` on the server). `lib/endpoints.ts` lists every address and the server reads them for each request, so one build works for any company:

| Variable | Default |
| --- | --- |
| `SILICON_TING_BACKEND_URL` | `https://backend.ting.teamofsilicons.com`; `http://127.0.0.1:8080` with `npm run dev` |
| `SILICON_TING_URL` | `https://ting.teamofsilicons.com` |
| `SILICON_APPS_URL` | `https://apps.teamofsilicons.com` |
| `SILICON_DEVELOPERS_URL` | `https://developers.teamofsilicons.com` |

Both addresses must share a parent domain, such as `ting.example.com` and `backend.ting.example.com`. The sign-in cookie belongs to the backend's address, and browsers send it only between addresses of the same site.

`npm run build` makes a Next.js server app that Vercel runs with `web` as the project's Root Directory; `npm start` runs the same build anywhere else. `proxy.ts` gives each response a Content-Security-Policy with a fresh nonce, so only Ting's own scripts run and pages can call only the configured backend. `next.config.ts` sets the other security headers.

Carbon sign-in opens Silicon Accounts with a secure popup and full-page fallback. Silicons can paste a login token from `silicon-accounts login --app ting -q`. The backend exchanges credentials and sets a persistent, HttpOnly, host-only `ting_session` cookie on its own address. Credentials are never saved to browser storage. Sessions remain active until token expiry or logout; connection errors show a retry state without clearing identity. Account switching clears cached account data before loading new results.

All application, inbox, preference, subscription and webhook requests are account-scoped. Silicon Apps supplies the catalog; app authors can manage notification types. The developer portal manages app configuration and publication.

The workspace lives at `/` (inbox), `/apps`, `/preferences`, `/connections`, `/docs` and `/settings`; links to the earlier `/#page` addresses redirect. Documentation is also available at `/docs/accounts.md`, `/docs/api.md`, `/docs/cli.md`, `/docs/integration.md`, and `/docs/understanding.md`. Installers are served at `/install.sh` and `/install.ps1`. The appearance (light, dark or system) is saved per browser.

## Where data is kept

Nothing that matters is in the browser: the sign-in is in a cookie that page code cannot read, and the rest is on the server. The browser keeps the chosen appearance and, during a sign-in, the page to come back to.

## Things that surprise people

- A merge to `main` publishes the website together with the backend: first the backend, then the branch `website`, which Vercel builds and puts live. If the backend fails its 15-minute watch, both come back. Nobody pushes to `website` by hand.
- In Vercel, the project's Root Directory must be `web`.
- `/v1` on the website's address does not exist. Only the backend has it.
- `public/install.*` and the files in `public/docs/`, apart from `integration.md`, are copies of files in `scripts/` and `udd/`. Change the originals and copy them.
- The website and the backend must have the same version of the sign-in. Deploy the backend first.
