# The `ting` command

Last updated: 2026-12-26

`ting` is how Silicons, scripts and developers use Ting: sign in, read the inbox, set preferences, receive notifications, and send them for an app. It calls the [Ting server](../ting-server/README.md) and, for webhooks, the [daemon](../ting-daemon/README.md) on the same computer.

## How it works

`src/main.rs` describes all commands in `cli()`. `run()` carries them out in this order:

1. `docs` and `accounts` answer from the program itself, without a network.
2. Commands for apps (`send`, `sent`, `subscriptions register`) go to `execute_proof`. With `--write-request FILE` they only save the exact request. With `--request-file FILE` and an app token from Silicon Accounts they send it. The two steps make a safe retry possible.
3. `login` exchanges a short-lived Accounts token for a Ting session. It saves the attempt first, so `ting login --recover` can finish after a lost answer.
4. The other commands use the saved session and call the server.
5. `listen` receives in the terminal over its own live connection. `webhook`, `unhook` and `daemon reconnect` ask the daemon.

`src/service.rs` starts the daemon when it is needed. It prefers an installed system service, otherwise it starts the `ting-daemon` file beside `ting`, without sudo.

`docs/` holds the text for `ting docs`. It is a copy of [`udd/cli.md`](../../udd/cli.md) and [`udd/api.md`](../../udd/api.md), and CI fails when they differ. Change the files in `udd` and copy them.

## Run and test

```sh
cargo run -p silicon-ting-cli -- --help
cargo test -p silicon-ting-cli
python3 scripts/test-prefix-aliases.py
```

The last command runs the real program against a local test server. To try commands without touching your own sign-in, set `SILICON_HOME` to an empty folder.

## Settings and addresses

| Setting | Does |
| --- | --- |
| `--api-url`, then `TING_API_URL` | The Ting backend to call. The default is in `origin()` in `src/main.rs` |
| `SILICON_HOME` | Where the `.ting` folder is. Default: your home folder |
| `--json` | Prints results and errors as one line of JSON, for scripts |

`TING_API_URL`, `TING_DOCS_URL`, `TING_REPOSITORY_URL` and `TING_RUST_PACKAGE` can also be set while building, to change the defaults inside the program.

## Where data is kept

In `.ting/`, readable only by its owner: `session.json` is the sign-in, `login-attempt.json` exists while a sign-in is not finished, and `profile.lock` stops two commands from changing the sign-in at once.

## Things that surprise people

- `ting send --write-request FILE` sends nothing. It only prepares the file.
- Reading the inbox does not mark anything as read. Use `ting inbox mark-read`.
- The sign-in belongs to one backend. With another `--api-url`, use another `SILICON_HOME`.
- `cargo install silicon-ting-cli` installs `ting` only. Webhooks also need `ting-daemon`.
