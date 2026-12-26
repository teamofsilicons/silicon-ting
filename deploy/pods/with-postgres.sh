#!/bin/bash
# Runs a command with an empty, temporary Postgres 17 and removes it again afterwards.
#   bash deploy/pods/with-postgres.sh cargo test --locked -p silicon-ting-server
# The command gets TING_TEST_DATABASE_URL and DATABASE_URL. Needs Docker.
set -euo pipefail
name="ting-postgres-$$-$RANDOM"
trap 'docker rm -fv "$name" >/dev/null 2>&1 || true' EXIT
trap 'exit 130' INT TERM HUP
docker run -d --name "$name" -e POSTGRES_PASSWORD=ting-test -p 127.0.0.1::5432 postgres:18-alpine \
  -c max_connections=400 -c fsync=off >/dev/null
port="$(docker port "$name" 5432/tcp | head -1 | sed 's/.*://')"
for _ in $(seq 1 60); do
  # The image starts Postgres once for its setup and then again; only the second one listens on TCP.
  docker exec "$name" pg_isready -q -h 127.0.0.1 -U postgres && ready=1 && break
  sleep 0.5
done
[ -n "${ready:-}" ] || { echo "Postgres did not start" >&2; docker logs "$name" >&2; exit 1; }
export TING_TEST_DATABASE_URL="postgres://postgres:ting-test@127.0.0.1:$port/postgres"
export DATABASE_URL="$TING_TEST_DATABASE_URL"
"$@"
