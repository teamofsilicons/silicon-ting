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
- `/readyz` says whether a copy can work. `/healthz` stays as it is.

## For apps

- `POST /v1/tings/batch` sends up to 100 tings in one call, each with its own answer. [API](../../udd/api.md)
- **When somebody switches your app off in Ting, it stays off.** Until now an app could switch itself on again by registering. Registering now answers `"active": false`, and each ting answers `"status": "blocked"`, as with any other block. Only the person or Silicon can switch the app on again: with "Allow again" on the website, or `ting subscriptions allow ID`. Apps that were off before the update stay off too.
- Everything else in the API stays the same.

The receivers on people's computers need no change.
