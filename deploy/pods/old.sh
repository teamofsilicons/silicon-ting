#!/bin/bash
# Builds an image of the last Ting server with SQLite (v0.4.0), only for testing that its data can move: old.sh NAME
set -euo pipefail
# The only change: it also trusts the test's own certificates, as newer versions do.
docker build -q -t "$1" -f - "https://github.com/teamofsilicons/silicon-ting.git#v0.4.0" << 'EOF'
FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
RUN sed -i 's/"rustls-tls"\]/"rustls-tls", "rustls-tls-native-roots"]/' crates/ting-server/Cargo.toml && grep -q native-roots crates/ting-server/Cargo.toml \
    && cargo build --release -p silicon-ting-server
FROM gcr.io/distroless/cc-debian13
COPY --from=build /src/target/release/ting-server /server
ENTRYPOINT ["/server"]
EOF
