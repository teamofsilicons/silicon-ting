# Ting daemon

Last updated: 2026-12-29

`ting-daemon` runs in the background on a user's computer. It receives notifications from the Ting server and passes them to programs on that computer (webhooks). There is one daemon per user account, for all of that user's profiles. The `ting` command starts it when needed. [installers](../../installers/README.md) can make it start with the computer.

## How it works

Everything is in `src/main.rs`:

1. `run` takes a lock so that only one daemon runs, opens the queue and starts the tasks below.
2. `serve` and `control` answer the `ting` command over a local socket. `authenticate` checks that the caller is the same user, that the profile is private and that its session token matches.
3. `socket_loop` keeps one live connection to the Ting server. It signs in each webhook's owner again after a reconnect, saves what arrives in the queue, and only then tells the server that it was delivered.
4. `workers` starts one `forward` task for each webhook that has something waiting. They do not block each other.
5. `forward` sends up to 100 notifications as `POST {"tings":[…]}` with the header `Ting-Webhook-Id` and, if a secret was set, `Authorization: Bearer …`.

What the receiving program answers decides what happens next:

- **204** means "I have saved it". The daemon marks the notifications as read on the server and removes them from the queue.
- **Anything else** is a failure. The daemon tries again after about a minute. With a health address it checks that every 5 seconds first.
- **After 12 hours of failures** the webhook is paused. `ting daemon reconnect` starts it again.

## Run and test

```sh
cargo run -p silicon-ting-daemon
cargo test -p silicon-ting-daemon
ting daemon status
```

The first command works only when no other daemon is running for your account.

## Settings and addresses

The daemon has no settings. The `ting` command tells it which Ting backend to use, and that is saved with each webhook. The local socket is `/var/tmp/silicon-ting/daemon.sock`, or a named pipe on Windows. Both come from `daemon_socket()` in the [client library](../ting-client/README.md).

## Where data is kept

In `~/.ting-daemon/`, readable only by its owner:

- `queue.sqlite3` holds the webhooks, with their URLs and secrets, and the notifications that are waiting.
- `daemon.log` holds start-up errors when `ting` started the daemon. `startup.lock` stops two commands from starting it at once.

Do not delete this folder during an update. Webhook URLs and secrets exist only here.

## Things that surprise people

- Only status 204 counts as success, not 200.
- A program can get the same notification twice, for example when its 204 got lost. Use the notification's `id` to notice that.
- All profiles share one connection, so all active webhooks must use the same Ting backend. Another one is refused with `daemon_api_conflict`.
- `~/.ting-daemon` is always in the real home folder. `SILICON_HOME` does not move it.
- The live connection trusts the certificate authorities of the computer too. Webhooks and other requests trust only those that browsers trust.
- Signing out pauses the webhooks of that profile.
