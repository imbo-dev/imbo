#!/bin/bash
# 真跑一遍 night.sh：真的虚拟机、压测、编译、装包，每轮只有几秒，只看走不走得通，数字不算。
# 在 try/ 里跑，库是另拷的一套卷（imbo-try-*），正式量数用的库、out/ 都不碰；不挡别人编译，
# 自己编译只用 2 个核。跑完拷贝和 try/ 都删，编译的中间结果留着，正式那次就快。
# 日志留在 out/try.log；有没走到的步骤，退出码 1。
set -u
cd "$(dirname "$0")"
export PATH=/opt/homebrew/bin:$PATH
d() { DOCKER_CONTEXT=colima-imbo-perf docker "$@"; }
if [ -f out/night.pid ] && kill -0 "$(cat out/night.pid)" 2>/dev/null; then echo "night.sh 在跑，不试"; exit 1; fi
[ ! -e try ] || { echo "try/ 还在，先看看是不是另一次没收干净"; exit 1; }
vols=$(for v in "" -old; do for k in opt pg data s3 snap; do echo "$v-$k"; done; done)
colima start imbo-perf >/dev/null 2>&1
mkdir -p try/out
cp -c *.sh *.py *.sql lab try/
cp -cR rel src try/
cp out/plan-*.json out/tokens.json try/out/
for v in $vols; do
  d run --rm -v "imbo-pf$v":/a:ro -v "imbo-try$v":/b imbo-pf bash -c 'cp -a /a/. /b/' || { echo "× 没拷成 $v"; exit 1; }
done
echo "$(date +%H:%M:%S) 拷好了"
(cd try && PF=imbo-try SHORT=1 BUILD_CPUS=2 HOLD=$PWD/hold ./night.sh 2)
cp try/out/night.log out/try.log
bad=0
for want in "安静：" "六轮和空转都跑完" "图标数字量完" "编好了，装上" "全部跑完"; do
  grep -q "$want" out/try.log || { echo "× 没走到「${want}」"; bad=1; }
done
for n in old-1x new-1x old-10x new-10x old-burst new-burst new-10x-0.2core fix-10x fix-burst fix-10x-0.2core; do
  for k in json watch.json slow.json; do [ -s "try/out/$n.$k" ] || { echo "× 没有 $n.$k"; bad=1; }; done
done
(cd try && python3 table.py > out/table.txt 2>&1) || { echo "× 表格没拼出来"; tail -3 try/out/table.txt; bad=1; }
grep -nE "×|unbound|not found|Traceback" out/try.log && bad=1
colima start imbo-perf >/dev/null 2>&1
for v in $vols; do d volume rm "imbo-try$v" >/dev/null || bad=1; done
colima stop imbo-perf >/dev/null 2>&1
rm -r try
[ $bad = 0 ] && echo "$(date +%H:%M:%S) 每一步都走到了"
exit $bad
