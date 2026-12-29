# Ting client library

Last updated: 2026-12-29

`silicon-ting-client` is the Rust library for calling Ting (`use ting_client::…`). The `ting` command and the daemon are built on it, and other Rust projects can use it from crates.io.

## How it works

- `src/lib.rs`:
  - `Client` sends HTTP requests to one Ting backend and turns errors into one `Error` type with a code, a message and a hint.
  - `Prepared` holds the exact bytes of an app's request. An app can save it before sending, and send the same bytes again if the first answer got lost.
  - `Profile` and `Session` read and write the private `.ting` folder with the saved sign-in.
  - `ipc` and `daemon_answers` talk to the daemon on the same computer.
- `src/endpoints.rs` holds every address that Ting uses, and the one way each is chosen. The command and the server both use it.
- `src/websocket.rs` is the live connection: `connect`, then `register`, `subscribe`, `watch_inbox`, `send` and `ack`, with `next_event` for what the server sends. `reconnect_delay` says how long to wait before trying again.
- `src/tls.rs` sets up every TLS connection. All of them offer post-quantum key exchange first. Requests trust the certificate authorities that browsers trust; live connections also trust those of the computer.
- `src/windows.rs` makes files and the named pipe private on Windows. macOS and Linux use file permissions.

A send goes like this: make a `Prepared`, get a proof from Silicon Accounts for the sending app, then call `prepared.execute(&client, &proof)`.

## Run and test

```sh
cargo test -p silicon-ting-client
cargo doc -p silicon-ting-client --no-deps --open
```

Full examples are in [api.md](../../udd/api.md).

## Settings and addresses

`src/endpoints.rs` has the default addresses. For each one, `Endpoint::resolve` looks at the flag, then the environment variable, then the saved setting, then the default. `Client::new` uses only the address that the caller gives it. Addresses must be HTTPS, or HTTP on the same computer, without a path. `SILICON_HOME` moves the `.ting` folder away from the home folder.

## Where data is kept

In `.ting/session.json` inside `SILICON_HOME` or the home folder, readable only by its owner. It holds the Ting sign-in, so treat it like a password. `.ting/config.json` holds the saved addresses. The library writes them only when the caller asks.

## Things that surprise people

- Nothing is retried by itself. After an unclear answer, send the same `Prepared` again.
- The library never confirms notifications by itself. The caller must call `ack`.
- A saved sign-in works only with the Ting backend and the Accounts that it came from.
- A server with a certificate of a company's own authority works for live connections, but not for requests.
- The library brings its own TLS crypto, and neither uses nor changes the default provider of your program.
- Redirects are not followed, and a request stops after 30 seconds.
- The daemon's address is fixed for the whole computer, `/var/tmp/silicon-ting/daemon.sock` or a named pipe on Windows. `SILICON_HOME` does not change it.
- crates.io shows the README of the whole project. This file is left out of the package.
