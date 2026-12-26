# Ting's backend as pods

Last updated: 2026-12-26

A pod is one running copy of the backend. Any number of copies share one Postgres database and nothing else, so each of them can stop at any moment.
Nothing here is live yet: today's server still uses SQLite and the files in `deploy/`.

## What is here

| File | What it does |
| --- | --- |
| `../../Dockerfile` | The image: `/server` and `/move-data`, no shell, for ARM and Intel |
| `../pod.yaml` | What the infrastructure has to provide: settings, secrets, size, number of copies |
| `two-copies.sh` | The whole test: two copies, a crash, a restart, and every API call |
| `with-postgres.sh` | Runs a command with an empty temporary Postgres, for the Rust tests |
| `services.py` | Stand-ins for Accounts and Apps, with made-up people |
| `ting_test.py`, `two_copies.py`, `every_call.py` | The checks |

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
2. `/server serve` answers on port 8080. `/healthz` says that the program runs, `/readyz` that its database answers.
3. On `SIGTERM`, `/readyz` says 503 at once and the copy goes on for 5 seconds, until the load balancer has noticed. Then it finishes its requests, closes live
   connections with code 1012 ("restart"), and ends. All of that takes less than 25 seconds.

## How copies work together

- **Order:** each recipient has one row that every change locks first. It gives each ting its time, always later than the one before. So one person's tings are in the same
  order everywhere, and different people never wait for each other.
- **Waking up:** a copy that stores a ting tells the others through Postgres (`LISTEN/NOTIFY`), and only the connections it is for look into the database. That message is a hint: every
  copy also looks by itself every 5 seconds, so a lost hint costs seconds, not a ting.
- **A crash:** each copy renews its row in `copies` every 5 seconds. After 15 seconds without that, another copy frees its webhooks. Receivers connect again by themselves.
- **Timed work** (daily digest, clean-up, repeated sign-outs) is claimed in the database, so one copy does it.

## What surprises people

- **A webhook may get a ting twice**, after a crash or when a confirmation got lost. It never gets it zero times. Receivers sort that out by the ting's `id`; the installed ones do.
- **`TING_ENCRYPTION_KEY` must stay the same.** It opens the saved sign-ins. With another key, everybody has to sign in again.
- **All copies need the same settings.** `TING_TYPE_PREFIX_ALIASES` is read by `migrate` too.
- Addresses need HTTPS, except on the same computer. The tests use a throwaway certificate through `SSL_CERT_FILE`.
- 5 database connections per copy are enough, because none is held while Ting waits for Accounts. One of them listens for wake-ups.
- What a copy does by itself after starting: sends tings that wait for connected receivers, sends due digests, deletes expired tings, and repeats sign-outs at Accounts that failed.
  For a practice copy with real data, give it stand-ins for Accounts and Apps.

## Moving from SQLite

`/move-data` copies the two old files into the new database and compares every row. How: [`crates/ting-move-data/README.md`](../../crates/ting-move-data/README.md).
