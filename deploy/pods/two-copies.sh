#!/bin/bash
# Proves that two copies of Ting's backend work as one and that nothing gets lost, and tries every API call. Needs Docker and nothing else:
#
#   bash deploy/pods/two-copies.sh [IMAGE]
#
# Without IMAGE it builds one. PART=one, copies, calls or moved runs only that part. The checks are in two_copies.py, every_call.py and moved.py.
# With OLD_IMAGE, an image of the last version with SQLite (old.sh builds it), it also moves that server's data. Accounts and Apps are stand-ins (services.py).
# The network has no way out, no port is opened on this computer, and everything is removed at the end, also after a failure.
set -Eeuo pipefail
cd "$(dirname "$0")/../.."
exec < /dev/null
n="ting-pods-$$"
image="${1:-$n}"
clean() {
  docker ps -aq --filter "name=^$n-" | xargs docker rm -fv > /dev/null 2>&1 || true
  docker network rm "$n" > /dev/null 2>&1 || true
  docker volume rm "$n-certs" "$n-old" > /dev/null 2>&1 || true
  docker rmi "$n-tools" > /dev/null 2>&1 || true
  [ "$image" != "$n" ] || docker rmi "$n" > /dev/null 2>&1 || true
}
failed() {
  trap - ERR
  for c in 1 2 services; do
    echo "--- the last lines of copy $c:"
    docker logs --tail 200 "$n-$c" 2>&1 | grep -v '"message":"address"' | tail -15 | cut -c1-600 || true
  done
}
trap clean EXIT
trap failed ERR
trap 'exit 130' INT TERM HUP
[ $# -gt 0 ] || docker build -q -t "$image" . > /dev/null
echo "The image: $(docker image inspect -f '{{.Architecture}}, {{.Size}} bytes' "$image")"
docker build -q -t "$n-tools" -f - deploy/pods > /dev/null << 'EOF'
FROM python:3.13-alpine
RUN apk add --no-cache openssl
COPY *.py /
EOF
docker network create --internal "$n" > /dev/null
docker volume create "$n-certs" > /dev/null

docker run -d --name "$n-db" --network "$n" --network-alias db -e POSTGRES_HOST_AUTH_METHOD=trust postgres:18-alpine > /dev/null
for _ in $(seq 120); do docker exec "$n-db" pg_isready -q -h 127.0.0.1 -U postgres && break; sleep 0.5; done
# As in production: a normal user that owns its own database.
docker exec "$n-db" psql -qU postgres -c "CREATE USER ting NOSUPERUSER" -c "CREATE DATABASE ting OWNER ting" -c "CREATE DATABASE calls OWNER ting"
sql() { docker exec "$n-db" psql -U ting -d "${2:-ting}" -Atc "$1"; }

docker run -d --name "$n-services" --network "$n" --network-alias backend.accounts.teamofsilicons.com \
  --network-alias backend.apps.teamofsilicons.com --network-alias accounts.teamofsilicons.com --network-alias apps.teamofsilicons.com -v "$n-certs:/certs" "$n-tools" python -u /services.py > /dev/null
for _ in $(seq 60); do docker logs "$n-services" 2>&1 | grep ready >/dev/null && break; sleep 0.5; done
docker run -d --name "$n-tester" --network "$n" -v "$n-certs:/certs:ro" -e TING_ACCOUNTS_WEBHOOK_SECRET=made-up-webhook-secret -e KEEP_GOING="${KEEP_GOING:-}" \
  "$n-tools" sleep 86400 > /dev/null

# As a pod runs it: read-only disk, no administrator, no special rights, little memory. The addresses of the other services are the defaults.
settings=(
  --network "$n" --read-only --tmpfs /tmp:size=8m --cap-drop ALL --security-opt no-new-privileges --memory 256m --memory-swap 256m --cpus 1
  -v "$n-certs:/certs:ro" -e SSL_CERT_FILE=/certs/ca.pem
  -e TING_ENCRYPTION_KEY=0101010101010101010101010101010101010101010101010101010101010101
  -e TING_ACCOUNTS_APP_SECRET=made-up-app-secret -e TING_ACCOUNTS_WEBHOOK_SECRET=made-up-webhook-secret
  -e 'TING_TYPE_PREFIX_ALIASES={"cells":"silicon-cells"}'
)
database=ting
# copy NUMBER: starts a copy, with nothing left from the one before it
copy() {
  docker rm -f "$n-$1" > /dev/null 2>&1 || true
  docker run -d --name "$n-$1" --network-alias "ting-$1" "${settings[@]}" -e DATABASE_URL="postgres://ting@db/$database" "$image" serve > /dev/null
  for _ in $(seq 100); do
    docker exec "$n-tester" python -c "import urllib.request as u; u.urlopen('http://ting-$1:8080/readyz', timeout=1)" > /dev/null 2>&1 && return
    sleep 0.2
  done
  echo "FAILED: copy $1 does not get ready"; return 1
}
migrate() { docker run --rm "${settings[@]}" -e DATABASE_URL="postgres://ting@db/$1" "$image" migrate; }
step() { docker exec "$n-tester" python -u "/$1.py" "${@:2}"; }
# during STEP COMMAND...: runs the command once the step says that its requests are running
during() {
  docker exec "$n-tester" rm -f /tmp/step
  docker exec "$n-tester" sh -c "python -u /two_copies.py $1 > /tmp/step 2>&1; echo \"END \$?\" >> /tmp/step" &
  local waiting=$!
  for _ in $(seq 240); do docker exec "$n-tester" grep -qE 'RUNNING|END' /tmp/step 2>/dev/null && break; sleep 0.25; done
  "${@:2}"
  wait $waiting
  docker exec "$n-tester" grep -vE 'RUNNING|END' /tmp/step
  docker exec "$n-tester" grep -q 'END 0' /tmp/step
}
ended() { # NUMBER SECONDS: the copy ends by itself, with code 0 and in time
  local start code; start=$(date +%s)
  code=$(docker wait "$n-$1")
  echo "        copy $1 ended with code $code after $(( $(date +%s) - start )) s"
  [ "$code" = 0 ] && [ $(( $(date +%s) - start )) -le "$2" ]
}
freeze_first() { docker pause "$n-1" > /dev/null; sleep 25; docker unpause "$n-1" > /dev/null; }
restart_first() { stop_first && copy 1; }
crash_first() { docker kill "$n-1" > /dev/null; copy 1; }
stop_first() { docker kill -s TERM "$n-1" > /dev/null; ended 1 25; }

echo "The database is prepared by its own command"
refusal=$(docker run --rm "${settings[@]}" -e DATABASE_URL="postgres://ting@db/ting" "$image" serve 2>&1) && { echo "FAILED: serve started on an empty database"; exit 1; }
echo "$refusal" | grep -q 'ting-server migrate' || { echo "FAILED: $refusal"; exit 1; }
echo "  ok    serve refuses an empty database and says what to do"
migrate ting > /dev/null & first=$!
migrate ting > /dev/null
wait $first
migrate ting > /dev/null
migrate calls > /dev/null
echo "  ok    two migrations at once, and one more, do no harm"

if [ "${PART:-one}" = one ]; then
echo "One copy alone, with requests, a live connection and two webhooks all the time"
copy 1
sleep 5
echo "        idle: $(docker stats --no-stream --format '{{.MemUsage}}, {{.CPUPerc}} CPU' "$n-1")"
step two_copies one_type
during alone_stopping restart_first
during alone_killed crash_first
fi

if [ "${PART:-copies}" = copies ]; then
copy 1
copy 2
sleep 5
echo "        idle: $(docker stats --no-stream --format '{{.MemUsage}}, {{.CPUPerc}} CPU' "$n-1")"
step two_copies together
echo "        database connections of each copy: $(sql "SELECT count(*) FROM pg_stat_activity WHERE datname='ting' AND pid<>pg_backend_pid() GROUP BY client_addr" | xargs)"
step two_copies offline

echo "4. Copy 1 is told to stop in the middle of requests"
during stopping stop_first
echo "Copy 1 stands still for 25 seconds and then goes on"
copy 1
during frozen freeze_first
echo "Copy 1 is killed without a warning"
during killed docker kill "$n-1"

copy 1
step two_copies before_restart
sql "INSERT INTO tings(id,ctx,app,recipient,type,created,body,silent,read) SELECT 'msg_old'||g, ctx, app, recipient, type, '2020-01-01T00:00:00.000000Z', body, false, true
     FROM (SELECT * FROM tings WHERE NOT silent ORDER BY created DESC LIMIT 1) t, generate_series(1,1500) g" > /dev/null
docker rm -f "$n-1" "$n-2" > /dev/null
copy 1
copy 2
step two_copies again
step two_copies expired
[ "$(sql "SELECT count(*) FROM tings WHERE id LIKE 'msg_old%'")" = 0 ] || { echo "FAILED: expired tings are still stored"; exit 1; }
# The two that were killed above are still listed. The new ones remove them after 15 seconds without a sign of life.
for _ in $(seq 60); do listed=$(sql "SELECT count(*) FROM copies"); [ "$listed" = 2 ] && break; sleep 0.5; done
[ "$listed" = 2 ] || { echo "FAILED: $listed copies are listed, but 2 run"; exit 1; }
echo "  ok    killed copies are taken off the list by the others"
for c in 1 2; do docker kill -s TERM "$n-$c" > /dev/null; ended $c 25; done
[ "$(sql "SELECT count(*) FROM copies")" = 0 ] || { echo "FAILED: a stopped copy left its row"; exit 1; }
fi

if [ "${PART:-calls}" = calls ]; then
echo "Every API call"
database=calls
copy 1
copy 2
step every_call
for c in 1 2; do
  if docker logs "$n-$c" 2>&1 | grep -E 'ting_[0-9a-f]{64}|sap_|slt_|sar_|Grüße' | head -3 | grep .; then echo "FAILED: the log of copy $c holds a token or a message"; exit 1; fi
done
echo "  ok    no token and no message text in the logs"
fi
if [ -n "${OLD_IMAGE:-}" ] && [ "${PART:-moved}" = moved ]; then
echo "A server with SQLite is used, and then its data moves to Postgres"
docker rm -f "$n-1" "$n-2" > /dev/null 2>&1 || true
docker volume create "$n-old" > /dev/null
docker run -d --name "$n-1" --network-alias ting-1 --network-alias ting-2 "${settings[@]}" -v "$n-old:/data" -e RUST_LOG=info -e TING_BIND=0.0.0.0:8080 -e TING_DATABASE_PATH=/data/ting.sqlite \
  -e TING_PUBLIC_ORIGIN=https://backend.ting.teamofsilicons.com -e TING_FRONTEND_ORIGIN=https://ting.teamofsilicons.com -e TING_DOCS_URL=https://ting.teamofsilicons.com/docs "$OLD_IMAGE" > /dev/null
for _ in $(seq 100); do docker exec "$n-tester" python -c "import urllib.request as u; u.urlopen('http://ting-1:8080/healthz', timeout=1)" > /dev/null 2>&1 && up=1 && break; sleep 0.2; done
[ -n "${up:-}" ] || { echo "FAILED: the old server does not start"; exit 1; }
step moved fill
docker stop "$n-1" > /dev/null
docker rm "$n-1" > /dev/null
# The same as sqlite3's .backup: whole files without a -wal file.
docker run --rm --network none -v "$n-old:/data" "$n-tools" python -c '
import os, sqlite3
os.mkdir("/data/copy")
for name in ("ting.sqlite", "ting.sqlite.auth"):
    old, new = sqlite3.connect("/data/" + name), sqlite3.connect("/data/copy/" + name)
    old.backup(new); new.close(); old.close()'
for database in practice moved; do
  docker exec "$n-db" psql -qU postgres -c "CREATE DATABASE $database OWNER ting"
  migrate "$database" > /dev/null
  extra=(); [ "$database" = moved ] || extra=(--practice)
  moved=$(docker run --rm "${settings[@]}" -v "$n-old:/data:ro" -e DATABASE_URL="postgres://ting@db/$database" --entrypoint /move-data "$image" ${extra[@]+"${extra[@]}"} --from /data/copy/ting.sqlite 2>&1) || { echo "FAILED: $moved"; exit 1; }
  copy 1
  if [ "$database" = practice ]; then step moved practice; else copy 2; step moved goes_on; fi
  docker rm -f "$n-1" "$n-2" > /dev/null 2>&1 || true
done
fi
echo "All checks passed."
