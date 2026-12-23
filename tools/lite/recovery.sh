#!/bin/bash
# Lab-only, preserve both volume pairs even on success. Never run on a live installation.
set -eu -o pipefail
cd /opt/vorkiri-lite-lab
umask 077
export DOCKER_HOST=unix:///run/docker.sock
unset COMPOSE_FILE COMPOSE_PROJECT_NAME COMPOSE_PROFILES
[[ "${1:-}" == --confirmed-disposable-lab ]] || exit 2
[[ $(id -u) == 0 && $(pwd -P) == /opt/vorkiri-lite-lab && $(stat -c '%u:%a' .) == 0:700 ]]
[[ ! -e snapshot && ! -e snapshot.partial && ! -e recovery.log && -s client-fixture.json ]]
[[ $(docker ps -aq | wc -l) = 4 && $(docker volume ls -q | wc -l) = 2 ]]
[[ $(docker network inspect vklite27_default --format '{{.Internal}}') = true ]]
[[ -f soak.stop ]] && grep -qx 'PASS 3' soak.phases
python3 -IB report.py --soak >/dev/null
python3 -B -s -E -c 'import snapshot as s; s.files(s.SOURCE); s.identities(s.SOURCE)'
check() {
  # Only retry service readiness; do not retry an ambiguous account mutation.
  local ip
  ip=$(docker inspect "$1-edge-1" -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}')
  [[ "$ip" == 172.29.231.* ]]
  curl -fsS --noproxy '*' --max-time 5 --retry 5 --retry-connrefused --retry-delay 1 \
    --resolve "lite.invalid:18443:$ip" --cacert cert/ca.pem --cert client.pem --key client.key \
    https://lite.invalid:18443/api/v1/instance -o /dev/null
  python3 -B -s -E receipt.py "$2"
}
check vklite27 source
before=$(docker compose ps -q api)
test -n "$before"
docker compose up --force-recreate -d --wait --wait-timeout 60 api edge >recreate.log 2>&1
[[ $(docker compose ps -q api) != "$before" ]]
check vklite27 source
echo RECREATE_OK
python3 -IB snapshot.py backup
python3 -IB snapshot.py verify
check vklite27 source
# A second backup must not replace the first or stop the services.
if python3 -IB snapshot.py backup >/dev/null 2>&1; then exit 3; fi
python3 -IB snapshot.py verify
[[ $(docker compose ps -q | wc -l) = 4 ]]
echo DUPLICATE_REFUSED
# Detach source without --volumes. Recovery uses an entirely new project and pair of volumes.
docker compose down --timeout 20 >detach.log 2>&1
[[ $(docker volume ls -q | wc -l) = 2 && -z "$(docker ps -aq)" ]]
python3 -IB snapshot.py restore
[[ $(docker volume ls -q | wc -l) = 4 ]]
check vkrecover28 restored
if python3 -IB snapshot.py restore >/dev/null 2>&1; then exit 4; fi
check vkrecover28 restored
echo REPEAT_RESTORE_REFUSED
[[ -z "$(ss -H -ltnu '( sport = :7881 or sport = :7882 or sport = :18443 or sport = :8080 or sport = :7880 or sport = :5432 )')" ]]
echo RECOVERY_OK
