# Publishing Ting

Keep the workspace, five Cargo package versions, `apps.yaml`, the frontend package version and the default version in both installers in sync. Copy the docs and installers before building. The tests need Docker for a temporary Postgres:

```sh
cp udd/cli.md crates/ting-cli/docs/cli.md
cp udd/api.md crates/ting-cli/docs/api.md
cp udd/*.md web/public/docs/
cp scripts/install.sh scripts/install.ps1 web/public/
cargo check --locked --workspace
bash deploy/pods/with-postgres.sh cargo test --locked --workspace
cargo fmt --all --check
```

A new version is part of an ordinary release. Raise the version and write its notes; a push to `staging` then builds and starts every package, and after a merge to `main`, once the backend was watched for 15 minutes, exactly these files are published. [`deploy/packages.toml`](../deploy/packages.toml) says what that is, and [DEPLOYS.md](https://github.com/teamofsilicons/silicon-infrastructure/blob/main/DEPLOYS.md#packages) how it works and what to do when it stops. The notes are in `release-notes/VERSION.md`.

[`release.yml`](../.github/workflows/release.yml) builds x86_64 and ARM64 on Linux, macOS and Windows. Each archive has `ting` and its companion `ting-daemon`. Every build starts its program with an empty profile (`--help`, `accounts --json`, `login status --json`), and stops when an answer is wrong. Then `scripts/package-apps.py` puts all six into the one archive that Silicon Apps gets.

What is published, in this order: the crates `silicon-ting-client` and `silicon-ting-cli`, the release on GitHub with the six archives and `SHA256SUMS`, and `ting` on Silicon Apps.

The assembler verifies every native archive against its published checksum, accepts only the two expected regular executable files, and uses Silicon Apps' pack validation. It includes licenses and service instructions beside each target. The daemon remains a companion executable; the CLI starts it on demand.

## Backend and frontend

[Backend deployment](../deploy/README.md) says how the backend goes live. The website goes live in the same run, right after the backend, and comes back with it if the backend fails.

Verify the live sign-in, persistent browser and CLI sessions, logout, public docs and installed package version. Keep GitHub native archives available because optional system service installers download those versioned files and verify `SHA256SUMS`.
