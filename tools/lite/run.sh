#!/bin/bash
# On a prepared, empty lab only; no automatic deletion or installation.
set -eu -o pipefail
cd /opt/vorkiri-lite-lab
umask 077
export DOCKER_HOST=unix:///run/docker.sock
test "$(id -u)" = 0
test -z "$(docker ps -aq)"; test -z "$(docker volume ls -q)"
test ! -e /sys/fs/cgroup/vklite27.slice
test -z "$(docker network ls -q --filter name=vklite27)"
test -z "$(ss -H -ltnu '( sport = :7881 or sport = :7882 or sport = :18443 or sport = :8080 or sport = :7880 or sport = :5432 )')"
docker compose config -q
stage() (
  name=$1
  shift
  test ! -e "$name.jsonl"; test ! -e "$name.stop"
  python3 -IB sample.py "$name" & monitor=$!
  finish() { touch "$name.stop"; wait "$monitor"; }
  trap finish EXIT
  sleep .4
  "$@"
)
start() {
  docker compose up -d --wait --wait-timeout 60 pg >pg.log 2>&1
  python3 -IB prepare.py initdb
  docker compose up --no-start --no-deps api >create.log 2>&1
  test "$(docker volume inspect vklite27_files -f '{{index .Labels "com.docker.compose.project"}}')" = vklite27
  docker run --pull never --rm --network none --read-only --cap-drop ALL --cap-add CHOWN --security-opt no-new-privileges -v vklite27_files:/files --entrypoint chown vklite27-pg:offline 10001:10001 /files
  docker compose up -d --wait --wait-timeout 50 >up.log 2>&1
  sleep 3
  test "$(docker network inspect vklite27_default --format '{{.Internal}}')" = true
  test "$(docker compose ps -q | wc -l)" = 4
  docker inspect $(docker compose ps -q) --format '{{.Name}} {{.Id}} {{.RestartCount}} {{.State.OOMKilled}} {{json .HostConfig.PortBindings}}' | tee local-ids.txt
  test "$(grep -c ' 0 false {}$' local-ids.txt)" = 4
  test -n "$(find /sys/fs/cgroup/vklite27.slice -name 'docker-*.scope' -print -quit)"
}
stage boot2 start
stage idle2 sleep 12
EDGE=$(docker inspect vklite27-edge-1 -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}'); test -n "$EDGE"
request() { curl --noproxy '*' -sS --max-time 6 --resolve "lite.invalid:18443:$EDGE" --cacert cert/ca.pem "$@" https://lite.invalid:18443/api/v1/instance; }
code=$(request -o /dev/null -w '%{http_code}' 2>/dev/null || true); echo no-cert=$code; test "$code" != 200
request --cert client.pem --key client.key -f | python3 -c 'import json,sys;r=json.load(sys.stdin);assert r["name"]=="VorkiriLiteLab" and r["registration"]=="invite_only";print("MTLS_OK")'
case "${1:-short}" in
  soak)
    stage soak bash voice.sh 3 600 | tee soak.phases
    grep -qx 'PASS 3' soak.phases ;;
  short)
    for n in 2 3; do
      stage "voice$n" bash voice.sh "$n" | tee "voice$n.phases"
      grep -qx "PASS $n" "voice$n.phases"
    done ;;
  *) exit 2 ;;
esac
test "$(docker compose ps -q | wc -l)" = 4
docker inspect $(docker compose ps -q) --format '{{.Name}} {{.Id}} {{.RestartCount}} {{.State.OOMKilled}} {{json .HostConfig.PortBindings}}' | sort | diff -u <(sort local-ids.txt) -
test -z "$(ss -H -ltnu '( sport = :7881 or sport = :7882 or sport = :18443 or sport = :8080 or sport = :7880 or sport = :5432 )')"
cat /sys/fs/cgroup/vklite27.slice/memory.events
printf 'LAB_PASS\n'
