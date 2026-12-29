# Ting's backend as pods

Last updated: 2026-12-29

A pod is one running copy of the backend. Any number of copies share one Postgres database and nothing else, so each of them can stop at any moment.
Production runs this way. How a version goes live: [backend deployment](../README.md).

## What is here

| File | What it does |
| --- | --- |
| `../../Dockerfile` | The image: `/server` and `/move-data`, no shell, for ARM and Intel |
| `../pod.yaml` | What the infrastructure has to provide: settings, secrets, size, number of copies |
| `test.sh IMAGE` | All tests of a finished image. Ends with 0 only if everything passes |
| `two-copies.sh` | What `test.sh` runs: one copy that stops and crashes, two copies, and every API call |
| `with-postgres.sh` | Runs a command with an empty temporary Postgres, for the Rust tests |
| `services.py` | Stand-ins for Accounts and Apps, with made-up people |
| `old.sh NAME` | Builds an image of the last version with SQLite. `OLD_IMAGE=NAME PART=moved two-copies.sh IMAGE` then uses that server, moves its data and goes on with it |
| `ting_test.py`, `two_copies.py`, `every_call.py`, `moved.py` | The checks |

## Try it on your own computer

You need Docker and nothing else.

```bash
bash deploy/pods/two-copies.sh
```

The Rust tests need a database too:

```bash
bash deploy/pods/with-postgres.sh cargo test --locked -p silicon-ting-server -p silicon-ting-move-data
```

## How it runs

1. `/server migrate` prepares the database, once before each new version. `/server serve` never changes tables, and refuses a database that is not prepared.
2. `/server serve` answers on port 8080. `/health` and `/healthz` say that the program runs, `/readyz` that its database answers.
3. On `SIGTERM`, `/readyz` says 503 at once and the copy goes on for 5 seconds, until the load balancer has noticed. Then it finishes its requests, closes live
   connections with code 1012 ("restart"), and ends. All of that takes less than 25 seconds.

## How copies work together

- **Order:** each recipient has one row that every change locks first. It gives each ting its time, always later than the one before. So one person's tings are in the same
  order everywhere, and different people never wait for each other.
- **Waking up:** a copy that stores a ting tells the others through Postgres (`LISTEN/NOTIFY`), and only the connections it is for look into the database. That message is a hint: every
  copy also looks by itself every 30 seconds, so a lost hint costs seconds, not a ting.
- **A crash:** each copy renews its row in `copies` every 5 seconds. After 15 seconds without that, another copy frees its webhooks. Receivers connect again by themselves.
- **Timed work** (daily digest, clean-up, repeated sign-outs) is claimed in the database, so one copy does it.

## What surprises people

- **A webhook may get a ting twice**, after a crash or when a confirmation got lost. It never gets it zero times. Receivers sort that out by the ting's `id`; the installed ones do.
- **`TING_ENCRYPTION_KEY` must stay the same.** It opens the saved sign-ins. With another key, everybody has to sign in again.
- **All copies need the same settings.** `TING_TYPE_PREFIX_ALIASES` is read by `migrate` too.
- Addresses need HTTPS, except on the same computer. The tests use a throwaway certificate through `SSL_CERT_FILE`.
- 5 database connections per copy are enough, because none is held while Ting waits for Accounts. One of them listens for wake-ups.
- What a copy does by itself after starting: sends tings that wait for connected receivers, sends due digests, deletes expired tings, and repeats sign-outs at Accounts that failed.
  With real data to practise on, make the copy with `/move-data --practice` (see below).

## Moving from SQLite

`/move-data` copies the two old files into the new database and compares every row. How: [`crates/ting-move-data/README.md`](../../crates/ting-move-data/README.md).

**To practise with a copy of real data, use `/move-data --practice`.** It marks the database, and every server on it then hands out no tings, sends no digests, repeats no sign-outs and deletes
nothing. Its people are real, so one forgotten setting would otherwise send them everything that waits. The mark is in the database itself, so it can't be forgotten when the server starts; the server says so in its log.
Give it other secrets than the real ones all the same. For the real move, use an empty database and leave out `--practice`.
