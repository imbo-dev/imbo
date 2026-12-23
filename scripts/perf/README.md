# 量小机器扛不扛得住

线上是一台 t4g.micro：2 个核、1 GB 内存，PostgreSQL 和服务端同机。这一套在 Studio
上照样起一台，量日常请求要多久、吃多少内存。两台机器：不带 `V` 的是 2.0，`V=old`
的是 0.2.36 加升级前的库，共用 18520 端口，所以不同时开。

```sh
# 只做一次：自己的虚拟机和镜像
colima start -p imbo-perf --activate=false --ssh-config=false -c 4 -m 4 -d 40 --mount ~/imbo-perf:w
docker --context colima-imbo-perf build -t imbo-pf ~/imbo-perf

# 装机器：装发行版、还原库、放附件（库文件放在 db/ 里）
./setup.sh 升完-2.0.dump 附件-2.0.tar
V=old ./setup.sh 升级前-0.2.36.dump 附件-0.2.36.tar

# 2.0 这台还要补上它自己的东西：库是 0.2.36 造的，升上来一个频道一个话题都没有
./lab in su postgres -c "python3 /lab/fill.py"

# 挑账号：两头互相都是 share = all 的配成一对，前后相邻，端到端才量得到
./lab side python3 /lab/load.py plan 440 --plan plan-new.json
# 0.2.36 那台照搬 2.0 的名单（它的联系人列表里没有「分享给谁」，自己配不了对）
V=old ./lab side python3 /lab/load.py plan 440 --like plan-new.json --plan plan-old.json

# 跑一轮（照线上的 1 GB 起，量完收内存、处理器和最耗时的语句）
./round.sh mix 10x 220 6 --plan plan-new.json
./round.sh burst burst 280 --plan plan-new.json
V=old ./round.sh mix old-10x 220 6 --old --plan plan-old.json
```

| 文件 | 做什么 |
| --- | --- |
| `lab` | 起机器。`up big` 是 4 核 3 GB，还原和造数据用；`up prod` 照线上（内存 1 GB 加 1 GB 交换、盘 3000 次每秒 125 MB 每秒，核数看 `CPUS`） |
| `setup.sh` | 装发行版、还原库、放附件、重算统计 |
| `fill.py` | 给库补上 2.0 自己的频道、话题、提到谁、已读位置 |
| `load.py` | `plan` 挑账号（`--like` 照搬另一份名单）、`mix` 日常混合、`burst` 一拥而上、`once` 每种请求各来一次（看查询计划用） |
| `watch.py` | `on` 开 pg_stat_statements、`explain on` 打印计划、`sample` 量内存处理器连接数、`slow` 最耗时的语句、`speed` 标定这台此刻有多快 |
| `round.sh` | 一轮：起机器、起服务、标定、后台采样、跑负载、收慢语句 |
| `night.sh` | 夜里自己跑六轮、空转、图标数字，再编改后那版跑两轮，六点前还安静就把底那版（`src-base/`）也编了跑两轮，自己开关虚拟机，自己写和删编译的 hold 文件 |
| `night-dry.sh` | 假跑 `night.sh`：等待、虚拟机、压测、编译都换成假的，几秒走完每个分支。`night.sh` 开跑前自动先跑它 |
| `night-try.sh` | 真跑一遍最短的：每轮几秒，在 `try/` 和另拷的一套卷上，不挡别人编译。改过这里任何脚本，夜里跑之前先跑一次 |
| `badge.py`、`badge.sql` | App 图标上的数字一次多久：在副本里造一个 300 个群的账号和一个 100 人的群 |
| `build.sh` | 把 `src/` 编成 Linux 正式包放进 `rel-fix/`，量改后那版；`SRC`、`PKG` 换成别的目录 |
| `table.py` | 把 `out/` 里跑完的几轮拼成报告里的表格 |
| `probe.py` | 端到端量不到时用：发一条、把收到的每一帧打出来 |
| `Dockerfile`、`shim/` | 机器本身，和隔壁升级彩排那套一样 |

库和登录都是 t1ps 造的：800 个账号、43.5 万条消息、103 万份送达，十倍于线上现在的量。

**只在 Studio 安静的时候量**：负载 12 以下，而且 `vm_stat` 的换入每分钟少于 5000 页
（机器卡多半是在换页，光看负载不够）。容器自己限了核数，但主机忙一样会进数字里，
所以每轮都记下当时的负载和 `watch.py speed` 的标定值。量完 `colima stop imbo-perf`，
别让虚拟机空占内存。
