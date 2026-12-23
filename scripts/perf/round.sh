#!/bin/bash
# One round on the machine as production, with what it cost.
#   round.sh mix   <名字> <几个账号> <几分钟> [load.py 的其余参数]
#   round.sh burst <名字> <几台>              [load.py 的其余参数]
# V=old picks the other machine (0.2.36 and the database before the upgrade).
# Writes out/<名字>.json (what each request took), .watch.json (memory and
# processor, with how fast the container was just then) and .slow.json (the
# statements that took the most time). The release has to be installed
# already, and out/plan*.json made; see README.md.
set -eu
cd "$(dirname "$0")"
mode=$1 name=$2 n=$3; shift 3
secs=90
if [ "$mode" = mix ]; then minutes=$1; shift; secs=$(( ${minutes%%.*} * 60 + 150 )); fi
load=$(uptime | sed 's/.*averages*: //' | cut -d' ' -f1 | tr -d ,)
CPUS=${CPUS:-2} ./lab up prod
./lab in systemctl start imbo-server
# 冷起来的第一次查健康要几秒（它要算近 1 小时送达的 95 分位），所以等得久一点；
# 两分钟还没应答就是没起来，别让整夜的轮次卡在这。
for i in $(seq 1 60); do
  ./lab in curl -fsS --max-time 20 http://127.0.0.1:8080/v1/health >/dev/null 2>&1 && break
  [ $i = 60 ] && { echo "服务端没起来，看 /var/log/imbo-server.log"; exit 1; }
  sleep 2
done
./lab in python3 /lab/watch.py slow /out/$name.warm.json >/dev/null
speed=$(./lab in python3 /lab/watch.py speed)
rm -f out/$name.watch.json.stop
./lab in python3 /lab/watch.py sample $secs /out/$name.watch.json >/dev/null &
watcher=$! bad=
./lab side python3 /lab/load.py "$mode" "$n" ${minutes:-} --name "$name" "$@" || bad=1
touch out/$name.watch.json.stop       # 跑完就收，不等满
wait $watcher || true
rm -f out/$name.watch.json.stop
./lab in python3 /lab/watch.py slow /out/$name.slow.json
python3 - "$name" "$load" "$speed" <<'P'
import json, sys
name, load, speed = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])["speed_ms"]
w = json.load(open(f"out/{name}.watch.json"))
w["load"], w["speed_ms"] = float(load), speed
json.dump(w, open(f"out/{name}.watch.json", "w"))
print(f"{name}：负载 {load}，标定 {speed} 毫秒，峰值 {w['peak']}")
P
[ -z "$bad" ]
