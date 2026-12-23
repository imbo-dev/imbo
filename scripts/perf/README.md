# Measuring the server on a small machine

Production is one t4g.micro: 2 cores, 1 GB of memory, PostgreSQL and the
server on the same machine. This builds the same thing in a container on the
Studio and measures what the everyday requests cost there.

```sh
# once: the machine's image, and its own colima VM
colima start -p imbo-perf --activate=false --ssh-config=false -c 4 -m 4 -d 40 --mount ~/imbo-perf:w
docker --context colima-imbo-perf build -t imbo-pf ~/imbo-perf

./lab up big                                  # restoring and seeding: 6 cores, 6 GB
./lab in sh /rel/v2.0.0-alpha.1/deploy/install.sh v2.0.0-alpha.1
./lab in python3 /lab/watch.py on             # pg_stat_statements

./lab down && CPUS=2 ./lab up prod            # as production: 2 cores, 1 GB, slow disk
./lab side python3 /lab/load.py plan 240      # who to use, and what each can read
./lab in python3 /lab/watch.py sample 600 /out/m10.watch.json &
./lab side python3 /lab/load.py mix 220 10 --name m10
./lab in python3 /lab/watch.py slow /out/m10.slow.json
```

`load.py` and `watch.py` are the two that matter; `lab`, `Dockerfile` and
`shim/` build the machine and come from the upgrade rehearsal next door.
The database and the sign-ins come from there too: 800 accounts, half a
million messages, ten times what production holds.

Measure only while the Studio is quiet: `uptime` under 12. The container
limits its own processors, but a busy host still shows up in the numbers.
