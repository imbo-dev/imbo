#!/bin/bash
# The round that runs by itself at night, when nobody else is compiling.
#   night.sh 1     wait up to 20 minutes for a quiet machine; if it stays busy, leave it to the next try
#   night.sh 2     run whichever way it is, and say what the load was
# Before anything else it goes through itself once with everything heavy faked (night-dry.sh).
# macOS's own bash takes a Chinese character right after $name for part of the name: write ${name}.
# Holds off every window's cargo and xcodebuild while it runs (the hold file
# the coordinator set up, which expires by itself), and lets go however it
# ends. Starts this machine's own virtual machine and stops it at the end.
# Writes out/<name>.json and a line per step in out/night.log.
set -u
cd "$(dirname "$0")"
export PATH=/opt/homebrew/bin:$PATH
try=${1:-1}
hold=${HOLD:-$HOME/Imbo/build/slots/hold}
# 几个账号、几分钟、空转几秒、隔几秒看一次机器。SHORT 是 night-try.sh 用的，每轮几秒。
few=22 many=220 crowd=280 long=6 less=3 idle=120 tick=60
[ -z "${SHORT:-}" ] || { few=4 many=10 crowd=10 long=0.1 less=0.1 idle=3 tick=1; }
log=out/night.log
say() { echo "$(date '+%m-%d %H:%M:%S') $*" >> $log; echo "$(date +%H:%M:%S) $*"; }
hold_for() { [ -d "$(dirname "$hold")" ] && echo $(( $(date +%s) + ${1:-1800} )) > "$hold"; }
# 换入的页数是开机以来的总数，两次相减才是这一分钟换了多少。
swapins() { vm_stat | awk '/Swapins/ {gsub(/[^0-9]/, "", $NF); print $NF}'; }
# 上一次还没跑完就让它跑，别把它的 hold 删了。
if [ -f out/night.pid ] && kill -0 "$(cat out/night.pid)" 2>/dev/null; then say "第 $try 次：上一次还在跑，跳过"; exit 0; fi
# 先拿假的虚拟机和压测把这份脚本空走一遍，走不到头就不开。
if [ -z "${DRY:-}" ] && ! dry=$(./night-dry.sh 2>&1); then say "第 $try 次：× 空跑没走到头，不量：$dry"; exit 5; fi
echo $$ > out/night.pid
trap 'rm -f "$hold" out/night.pid; say "放开编译"' EXIT INT TERM

# 第一次跑成了，第二次就别再跑一遍。
if grep -q "六轮和空转都跑完" $log 2>/dev/null; then say "第 $try 次：已经跑完过了，跳过"; exit 0; fi
hold_for 2400
say "第 $try 次：等机器安静（最多 20 分钟）"
quiet=no mins=0 load=? din=?
was=$(swapins)
for mins in $(seq 1 20); do
  sleep $tick
  load=$(uptime | sed 's/.*averages*: //' | cut -d' ' -f1 | tr -d ,)
  now=$(swapins); din=$(( now - was )); was=$now
  say "第 $mins 分钟：负载 ${load}，换入 $din 页"
  if [ "${load%%.*}" -lt 12 ] && [ "$din" -lt 5000 ]; then quiet=yes; break; fi
done
say "等了 $mins 分钟，负载 ${load}，换入 $din 页/分钟，交换区 $(sysctl -n vm.swapusage)，安静：$quiet"
if [ $quiet = no ] && [ "$try" = 1 ]; then say "这次不跑，留给 05:30"; exit 3; fi

colima start imbo-perf >/dev/null 2>&1 || true
if ! DOCKER_CONTEXT=colima-imbo-perf docker info >/dev/null 2>&1; then say "× 虚拟机没起来，这次不跑"; exit 4; fi
# one <哪台（old 或空）> <其余照 round.sh>
one() {
  v=$1; shift
  hold_for 2700
  say "开始 ${v:-new} $*"
  V=$v ./round.sh "$@" >> $log 2>&1 || say "× $2 出错，接着跑下一轮"
}
# 一轮旧一轮新地跑，机器慢下来也落在两边身上。空转两分钟单量一次：没人用时它自己烧多少。
for pair in "mix 1x $few $long" "mix 10x $many $long" "burst burst $crowd"; do
  set -- $pair
  mode=$1 nm=$2; shift 2
  one old "$mode" "old-$nm" "$@" --old --plan plan-old.json
  one "" "$mode" "new-$nm" "$@" --plan plan-new.json
done
# 线上那台是按积分限速的：t4g.micro 的持续份额只有 2 个 vCPU 的 10%，积分用完
# 就只剩这么多。单量一轮十倍量，看掉到什么样。
# 0.2 个核上冷起来的第一次查健康要等很久，挡得比别的轮次久一点。
hold_for 3000
say "开始 new 十倍量、只给 0.2 个核"
CPUS=0.2 ./round.sh mix new-10x-0.2core $many $less --plan plan-new.json >> $log 2>&1 || say "× 0.2 核那轮出错"

for v in old ""; do
  hold_for 600
  V=$v ./lab up prod >/dev/null 2>&1
  V=$v ./lab in systemctl start imbo-server
  # 空转量的是「没人用时它自己烧多少」，所以先等冷起来的那阵忙完再开始。
  for i in $(seq 1 30); do
    V=$v ./lab in curl -fsS --max-time 20 http://127.0.0.1:8080/v1/health >/dev/null 2>&1 && break
    sleep 2
  done
  sleep 10
  V=$v ./lab in python3 /lab/watch.py sample $idle /out/${v:-new}-idle.watch.json >> $log 2>&1 || say "× ${v:-new} 空转没量上"
  say "空转量完 ${v:-new}"
done
say "六轮和空转都跑完，负载 ${load}，安静：$quiet"

# App 图标上的数字一次多久（push.rs 的 badge()）：在一份副本里造大账号和 100 人的群。
hold_for 1200
./lab in systemctl stop imbo-server
./lab in su postgres -c "python3 /lab/badge.py" >> $log 2>&1 && say "图标数字量完" || say "× 图标数字没量上"
./lab down >/dev/null 2>&1

# 改后那版：现编一份正式包，装到同一份库上（顺带跑新的迁移），十倍量和一拥而上各一轮。
hold_for 3600
say "开始编改后那版"
if ./build.sh >> $log 2>&1; then
  say "编好了，装上"
  export REL=$PWD/rel-fix
  ./lab up prod >/dev/null 2>&1
  if ./lab in sh /rel/v2.0.0-alpha.1/deploy/install.sh v2.0.0-alpha.1 >> $log 2>&1; then
    one "" mix fix-10x $many $long --plan plan-new.json
    one "" burst fix-burst $crowd --plan plan-new.json
    # 积分用完以后够不够，要看改后那版。
    CPUS=0.2 one "" mix fix-10x-0.2core $many $less --plan plan-new.json
  else say "× 改后那版没装上"; fi
  ./lab down >/dev/null 2>&1
else say "× 改后那版没编出来"; fi

# 有空档再量「底」那版（改后那版去掉体检的改法），单独看出体检省了多少：六点以前、机器还安静才量。
base() {
  local tag=v2.0.0-alpha.1
  hold_for 3600
  say "开始编底那版"
  SRC=src-base PKG=rel-base ./build.sh >> $log 2>&1 || { say "× 底那版没编出来"; return; }
  # 0037 的索引名在改后那版的程序里有，在这版里不该有。
  if tar -xzOf rel-base/$tag/imbo-server-linux-arm64.tar.gz imbo-server | grep -aq deliveries_acked; then
    say "× 编出来的还是改后那版，不量"; return
  fi
  export REL=$PWD/rel-base
  ./lab up prod >/dev/null 2>&1
  # 0037 是体检加的索引，留着的话底那版也用得上，就比不出来了。
  if ./lab in su postgres -c "psql -d imbo -q -1 -v ON_ERROR_STOP=1 -c 'DROP INDEX deliveries_acked' -c 'DELETE FROM _sqlx_migrations WHERE version = 37'" >> $log 2>&1 &&
     ./lab in sh /rel/$tag/deploy/install.sh $tag >> $log 2>&1; then
    one "" mix base-10x $many $long --plan plan-new.json
    one "" burst base-burst $crowd --plan plan-new.json
  else say "× 底那版没装上"; fi
  ./lab down >/dev/null 2>&1
}
load=$(uptime | sed 's/.*averages*: //' | cut -d' ' -f1 | tr -d ,)
if [ ! -s out/fix-10x.json ] || [ ! -s out/fix-burst.json ]; then say "改后那版没量全，底那版不量"
elif [ ! -d src-base ]; then say "没有 src-base，底那版不量"
elif [ "$(date +%H%M)" -ge 0600 ]; then say "过了六点，底那版不量"
elif [ "${load%%.*}" -ge 12 ]; then say "负载 ${load}，底那版不量"
else base; fi
colima stop imbo-perf >/dev/null 2>&1
say "全部跑完"
