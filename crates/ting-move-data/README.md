# Move the data to Postgres

Last updated: 2026-12-26

Until version 0.4, a Ting server kept everything in two SQLite files: `ting.sqlite` and `ting.sqlite.auth` (the sign-ins). Now it uses Postgres. `ting-move-data` copies both files into Postgres and then proves that nothing is missing. The old files are only read.

## Run it

1. Stop the old server, or it goes on writing things that the copy misses. For a practice run it can stay on.
2. Copy both files with SQLite's own command. Don't use `cp` while the server runs.

   ```sh
   sqlite3 /data/ting.sqlite ".backup '/copy/ting.sqlite'"
   sqlite3 /data/ting.sqlite.auth ".backup '/copy/ting.sqlite.auth'"
   ```

3. Prepare an empty Postgres database, with the same `TING_TYPE_PREFIX_ALIASES` as the old server: `ting-server migrate`
4. Move. No `ting-server` may use the new database yet.

   ```sh
   DATABASE_URL=postgres://… ting-move-data --from /copy/ting.sqlite
   ```

Exit code 0 means that everything is there and equal. With any other code nothing was changed in Postgres, and the message says why. If a row is the problem, it names the old table and row, never what is in it. Look at it with `SELECT * FROM tings WHERE rowid=17`.

**To try the new server with a copy of real data, add `--practice`.** Servers on that database then send nothing to anybody, whatever their settings are. Without it, a server sends every waiting ting to its real recipient as soon as they connect.

You can run it again with a newer copy, as often as you like. Postgres then has exactly what the newer copy has: also what was changed or deleted since.

## How it works

Everything happens in one Postgres transaction, with all of Ting's tables locked:

1. Check both files (whole, not in use, only tables and columns that this program knows) and the new schema.
2. Stop if somebody already used the new server: a server is running, or there are rows that do not come from the old files or from the last move.
3. Empty the tables and copy every row. The rows are also counted in a second way, so that a mistake in a query cannot hide some.
4. Read the old files again and compare them with Postgres, row by row. Each table gets a SHA-256 over all its rows.
5. Check that the old files did not change meanwhile, and write the counts and checksums into `data_moves`.

`src/tables.rs` says what goes where, `src/source.rs` reads SQLite, `src/target.rs` writes and compares.

## What is not copied one to one

The program does what the old server does each time it starts, and shows how many rows that concerns:

- Hooks lose their connection. Unread deliveries can be offered again.
- Live connections, and the rights and preferences of `session:…` recipients, are left out. They belong to connections that ended.
- Missing `silent_state`, type prefixes and preferences per type are added.
- Columns that an older version did not have get the old server's value: no digest, no waiting time zone, and the default Silicon Accounts for sign-ins.

New in Postgres are `tings.session_id` (from the body) and `recipients.last_created` (the time of the newest ting).

These rows go into `legacy_rows`, each as one JSON object with its old table and row number. The server never reads them:

- Everything from before Silicon Accounts: the `legacy_…` tables, and the old sign-ins in the `.auth` file (`auth.sessions` and so on). Bytes are written as `{"base64":"…"}`.
- Deliveries and `silent_state` whose hook or ting is gone. Postgres does not allow them in their own table.
- Preferences for a whole service, which are one per type now.

## What surprises people

- **It stops at the first value that Postgres cannot have**, instead of guessing: NULL where a value is needed, a yes/no that is neither 0 nor 1, a wrong type, a NUL character, text that is not UTF-8, a body that is not a JSON object, a `created` that is not a time. A `created` in another RFC 3339 form is copied exactly as it is.
- **A `-wal` file with content next to the old file stops it.** The newest rows are in there. Make the copy with `.backup`.
- **After the new server was used, it refuses to run again**, even if only the hourly cleaning removed something. Otherwise the new changes would get lost. Use an empty database.
- **Old tings are not cleaned up.** The old server deletes what is past its keeping time when it starts; here everything is copied, and the new server cleans up within an hour.
- `TING_ENCRYPTION_KEY` must stay the same. The program copies the encrypted sign-ins without opening them.
- Sign-ins only work with the Silicon Accounts that issued them. If the file is so old that it does not say which, they get the default address.

## Test it

The tests build old databases from the old server's own SQL (`tests/old/`), run the program and compare Postgres with what the old server itself makes of the same files.

```sh
bash deploy/pods/with-postgres.sh cargo test --locked -p silicon-ting-move-data
```
