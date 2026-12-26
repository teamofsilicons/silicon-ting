# Ting browser workspace

Last updated: 2026-12-26

The website at `ting.teamofsilicons.com`: the inbox, apps, preferences, connections, settings and documentation. People use it in a browser. It has no server code of its own, and all data comes from the [Ting server](../crates/ting-server/README.md).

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
2. Each page in `app/` shows one screen from `components/ting/`. Screens load their lists with `lib/use-list.ts`, which calls the backend through `lib/api.ts`.
3. While somebody is signed in, `workspace.tsx` keeps a WebSocket to `/v1/ws`. A message on it means that something changed, and the inbox loads again. After a lost connection it tries again by itself.
4. Sign-in opens a small window with `lib/accounts-popup.ts`. If the browser blocks it, the whole page goes to sign-in and comes back.

## Run and test

```sh
npm ci
npm run dev
npm run typecheck
npm run build
```

`npm run dev` needs a Ting server on this computer, with `TING_FRONTEND_ORIGIN` set to the address that `dev` prints. Otherwise the server refuses changes from the browser. There are no automatic browser tests; CI runs the build.

The development and build scripts disable Next.js telemetry before loading the framework, including in CI and production builds.

The development server proxies `/v1` and WebSockets to `127.0.0.1:8080`. Set `TING_DEV_API` to change that address. The production origin must route `/v1/*`, including WebSocket upgrades, to the backend and other paths to the frontend.

`npm run build` writes a static export to `dist/`; every page is client-rendered against `/v1`. Vercel serves it with clean URLs, so `/apps` serves `apps.html`. Next.js bootstraps each page with inline scripts, so the build finishes with `scripts/csp.mjs`, which hashes them into a per-page `<meta>` Content-Security-Policy. The static hosting header allows inline scripts and the meta policy narrows that to the exact hashes, so only Ting's own scripts run. `npm run preview` serves `dist/` locally.

Carbon sign-in opens Silicon Accounts with a secure popup and full-page fallback. Silicons can paste a login token from `silicon-accounts login --app ting -q`. The backend exchanges credentials and sets a persistent, HttpOnly, host-only `ting_session` cookie. Credentials are never saved to browser storage. Sessions remain active until token expiry or logout; connection errors show a retry state without clearing identity. Account switching clears cached account data before loading new results.

All application, inbox, preference, subscription and webhook requests are account-scoped. Silicon Apps supplies the catalog; app authors can manage notification types. The developer portal manages app configuration and publication.

The workspace lives at `/` (inbox), `/apps`, `/preferences`, `/connections`, `/docs` and `/settings`; links to the earlier `/#page` addresses redirect. Documentation is also available at `/docs/api.md`, `/docs/cli.md`, `/docs/integration.md`, and `/docs/understanding.md`. Installers are served at `/install.sh` and `/install.ps1`. The appearance (light, dark or system) is saved per browser.

## Where data is kept

Nothing that matters is in the browser: the sign-in is in a cookie that page code cannot read, and the rest is on the server. The browser keeps the chosen appearance and, during a sign-in, the page to come back to.

## Things that surprise people

- A merge to `main` publishes the website through Vercel. The backend is deployed separately.
- `vercel.json` exists twice, in the main folder and here, for builds that start in either folder. Change both.
- `public/install.*` and the files in `public/docs/`, apart from `integration.md`, are copies of files in `scripts/` and `udd/`. Change the originals and copy them.
- The website and the backend must have the same version of the sign-in. Deploy the backend first.
