set -eu -o pipefail
cd /opt/vorkiri-lite-lab
umask 077
case "$1" in 2|3) ;; *) exit 2;; esac
P=/opt/vklite27-peers
install -m 644 peers.py "$P/peers.py"
edge=$(docker inspect vklite27-edge-1 -f '{{.State.Pid}}')
api=$(docker inspect vklite27-api-1 -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}')
test "$edge" -gt 1
test "$(docker network inspect vklite27_default --format '{{.Internal}}')" = true
test -z "$(nsenter --target "$edge" --net ip -4 route show default)"
mode=login
if test ! -f owner.json; then
  python3 -IB -c 'import json,secrets;json.dump(dict(username="LabOwner",password=secrets.token_urlsafe(30)),open("owner.json","x"))'
fi
rows=$(docker compose exec -T pg psql -X -Atv ON_ERROR_STOP=1 -U vkowner -d vkdb -c 'SELECT count(*) FROM users;')
if test "$rows" = 0; then mode=register;fi
python3 -IB -c 'import json,sys;print(json.dumps(dict(owner=json.load(open("owner.json")),mode=sys.argv[1])))' "$mode" | nsenter -t "$edge" -n setpriv --reuid=nobody --regid=nogroup --clear-groups --no-new-privs env -i PATH=/usr/bin:/bin PYTHONPATH="$P/linuxpeer" OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 RAYON_NUM_THREADS=1 python3 -Bs "$P/peers.py" "$1" "$api" "${2:-20}" 2>peer-errors.log
