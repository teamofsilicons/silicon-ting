# syntax=docker/dockerfile:1
# Ting's backend as one small image: `serve` runs it, `migrate` prepares the database once before a new
# version, and /move-data copies an old SQLite server into Postgres. Nothing else is inside: no shell, no
# website, no settings and no secrets. deploy/pods/README.md says how to run it.
FROM rust:1.98.0-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=ting-target,target=/src/target \
    cargo build --release --locked -p silicon-ting-server -p silicon-ting-move-data \
    && install -D target/release/ting-server /out/server \
    && install -D target/release/ting-move-data /out/move-data

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /out/server /out/move-data /
# Every network interface; 127.0.0.1, the default elsewhere, is reachable only from inside.
ENV TING_BIND=0.0.0.0:8080 RUST_LOG=info
EXPOSE 8080
ENTRYPOINT ["/server"]
CMD ["serve"]
