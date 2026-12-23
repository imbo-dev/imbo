#!/bin/bash
# 空跑 night.sh：脚本和 bash 都是真的，等待、虚拟机、压测和编译换成假的，几秒走完每个分支。
# night.sh 开跑前自己先跑它。哪个分支没走到头，就打印那一段的日志，退出码 1。
set -u
cd "$(dirname "$0")"
tmp=$(mktemp -d); trap 'rm -r "$tmp"' EXIT
sleep() { :; }
colima() { :; }
docker() { :; }
uptime() { echo " 5:00  up 1 day, 1 user, load averages: $LOAD 1.00 1.00"; }
vm_stat() { echo "Swapins: 100."; }
date() { if [ "$*" = +%H%M ]; then echo 0500; else command date "$@"; fi; }
export -f sleep colima docker uptime vm_stat date
bad=0
# go <负载> <第几次> <有没有底那版> <日志里该有的话>...
go() {
  dir=$tmp/$1-$2-$3; mkdir -p "$dir/out" "$dir/Imbo/build/slots"
  cp night.sh "$dir/"; [ "$3" = base ] && mkdir "$dir/src-base"
  printf '#!/bin/bash\necho "{}" > "out/$2.json"\n' > "$dir/round.sh"
  printf '#!/bin/bash\n' | tee "$dir/lab" > "$dir/build.sh"
  chmod +x "$dir"/*.sh "$dir/lab"
  LOAD=$1 DRY=1 HOME=$dir /bin/bash "$dir/night.sh" "$2" > "$dir/said" 2>&1
  name="负载 $1、第 $2 次、$3"; shift 3
  for want in "$@" 放开编译; do grep -q "$want" "$dir/out/night.log" || { echo "× ${name}：没走到「${want}」"; miss=1; }; done
  grep -nE "unbound|not found|syntax|×" "$dir/said" && miss=1
  [ -f "$dir/out/night.pid" ] || [ -f "$dir/Imbo/build/slots/hold" ] && { echo "× ${name}：没收干净"; miss=1; }
  if [ $miss = 1 ]; then cat "$dir/said"; bad=1; fi
  miss=0
}
miss=0
all="六轮和空转都跑完 图标数字量完 编好了，装上"
go 30.5 1 nobase "第 20 分钟：负载 30.5" "留给 05:30"
go 3.2 1 nobase "第 1 分钟：负载 3.2" $all "没有 src-base，底那版不量" 全部跑完
go 3.2 1 base $all "开始编底那版" 全部跑完
go 30.5 2 nobase "第 20 分钟：负载 30.5" "安静：no" $all 全部跑完
[ $bad = 0 ] && echo "四种情形都走到头"
exit $bad
