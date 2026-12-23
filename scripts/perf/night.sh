#!/bin/bash
# The round that runs by itself at night, when nobody else is compiling.
#   night.sh 1     wait up to 20 minutes for a quiet machine; if it stays busy, leave it to the next try
#   night.sh 2     run whichever way it is, and say what the load was
# Holds off every window's cargo and xcodebuild while it runs (the hold file
# the coordinator set up, which expires by itself), and lets go however it
# ends. Starts this machine's own virtual machine and stops it at the end.
# Writes out/<name>.json and a line per step in out/night.log.
set -u
cd "$(dirname "$0")"
export PATH=/opt/homebrew/bin:$PATH
try=${1:-1}
hold=$HOME/Imbo/build/slots/hold
log=out/night.log
say() { echo "$(date '+%m-%d %H:%M:%S') $*" >> $log; echo "$(date +%H:%M:%S) $*"; }
hold_for() { [ -d "$(dirname "$hold")" ] && echo $(( $(date +%s) + ${1:-1800} )) > "$hold"; }
# 换入的页数是开机以来的总数，两次相减才是这一分钟换了多少。
swapins() { vm_stat | awk '/Swapins/ {gsub(/[^0-9]/, "", $NF); print $NF}'; }
trap 'rm -f "$hold"; say "放开编译"' EXIT INT TERM

# 第一次跑成了，第二次就别再跑一遍。
if grep -q "六轮和空转都跑完" $log 2>/dev/null; then say "第 $try 次：已经跑完过了，跳过"; exit 0; fi
hold_for 2400
say "第 $try 次：等机器安静（最多 20 分钟）"
quiet=no mins=0 load=? din=?
was=$(swapins)
for mins in $(seq 1 20); do
  sleep 60
  load=$(uptime | sed 's/.*averages*: //' | cut -d' ' -f1 | tr -d ,)
  now=$(swapins); din=$(( now - was )); was=$now
  say "第 $mins 分钟：负载 $load，换入 $din 页"
  if [ "${load%%.*}" -lt 12 ] && [ "$din" -lt 5000 ]; then quiet=yes; break; fi
done
say "等了 $mins 分钟，负载 $load，换入 $din 页/分钟，交换区 $(sysctl -n vm.swapusage)，安静：$quiet"
if [ $quiet = no ] && [ "$try" = 1 ]; then say "这次不跑，留给 05:30"; exit 3; fi

colima start imbo-perf >/dev/null 2>&1 || say "× 虚拟机没起来"
# one <哪台（old 或空）> <其余照 round.sh>
one() {
  v=$1; shift
  hold_for 1800
  say "开始 ${v:-new} $*"
  V=$v ./round.sh "$@" >> $log 2>&1 || say "× $2 出错，接着跑下一轮"
}
# 一轮旧一轮新地跑，机器慢下来也落在两边身上。空转两分钟单量一次：没人用时它自己烧多少。
for pair in "mix 1x 22 6" "mix 10x 220 6" "burst burst 440"; do
  set -- $pair
  mode=$1 nm=$2; shift 2
  one old "$mode" "old-$nm" "$@" --old --plan plan-old.json
  one "" "$mode" "new-$nm" "$@" --plan plan-new.json
done
for v in old ""; do
  hold_for 600
  V=$v ./lab up prod >/dev/null 2>&1
  V=$v ./lab in systemctl start imbo-server
  sleep 20
  V=$v ./lab in python3 /lab/watch.py sample 120 /out/${v:-new}-idle.watch.json >> $log 2>&1 || say "× ${v:-new} 空转没量上"
  say "空转量完 ${v:-new}"
done
./lab down >/dev/null 2>&1
colima stop imbo-perf >/dev/null 2>&1
say "六轮和空转都跑完，负载 $load，安静：$quiet"
