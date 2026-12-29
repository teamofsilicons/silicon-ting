# The next version of Ting

Not released yet. What changes after 0.4.0:

## If you run your own Ting server

**The server now needs Postgres.** Its SQLite files are no longer used, and it refuses to start while `TING_DATABASE_PATH` is still set, so that nobody continues with an empty database by accident.

To move your data, stop the old server and copy both files with SQLite's own command. Then, with `DATABASE_URL` set to an empty Postgres database:

```sh
ting-server migrate
ting-move-data --from /copy/ting.sqlite
```

It compares every row and leaves the old files as they are. Keep the same `TING_ENCRYPTION_KEY`, or everybody has to sign in again. To try it first with a copy of your real data, add `--practice`: the server then sends nothing to anybody. [All details](../../crates/ting-move-data/README.md)

- `ting-server migrate` runs once before each new version. The server itself never changes tables.
- Several copies of the server can share one database. A restart or a crash loses nothing. After a crash, a webhook may get a ting a second time, never not at all; receivers sort that out by its `id`.
- If the connection to Accounts or Apps breaks before an answer, for example because Accounts restarts, the server asks once more before it answers 503.
- `/readyz` says whether a copy can work. `/health` gives the same answer as `/healthz`, which stays as it is.
- **The address settings have new names**, and the server refuses to start while an old one is set, such as `TING_ACCOUNTS_URL`. [Settings](../../crates/ting-server/README.md#settings-and-addresses)
- For its calls to Accounts and Apps, the server now also trusts the certificate authorities of its computer.
- **The server no longer asks Accounts about a sign-in for each request**, but every 30 minutes. A sign-out at Accounts still counts at once, because Accounts announces it. If your Accounts cannot do that yet, the server asks every 3 minutes, and a sign-out takes that long at most.

## For apps

- `POST /v1/tings/batch` sends up to 100 tings in one call, each with its own answer. [API](../../udd/api.md)
- **When somebody switches your app off in Ting, it stays off.** Until now an app could switch itself on again by registering. Registering now answers `"active": false`, and each ting answers `"status": "blocked"`, as with any other block. Only the person or Silicon can switch the app on again: with "Allow again" on the website, or `ting subscriptions allow ID`. Apps that were off before the update stay off too.
- **Your proof is checked before anybody you name is looked up.** Without a good one the answer is always 403 `permission_denied`. Until now a call without a good proof got 404 for an account that doesn't exist.
- `/v1` answers only at `https://backend.ting.teamofsilicons.com`, no longer at the website's address.
- Everything else in the API stays the same.

## For everybody who uses `ting`

- `ting config` saves the addresses of Ting, Accounts and Apps, so a company can use its own. `--api-url` and `TING_API_URL` are gone: use `--ting-backend-url` and `SILICON_TING_BACKEND_URL`. [Addresses](../../udd/cli.md#addresses)
- In `ting accounts --json`, `accounts_url` is now `accounts_backend_url`.
- `ting subscriptions allow ID` switches an app on again that you had switched off.
- Live connections now trust the certificate authorities that browsers trust, besides those of the computer.

## Encryption

Every connection that Ting opens now offers post-quantum key exchange (X25519MLKEM768) first. Servers that don't know it still work.

The receivers on people's computers need no change.
