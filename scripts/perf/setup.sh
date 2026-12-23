#!/bin/bash
# 把一台机器装好：装发行版、还原库、放附件、重算统计。库文件和附件包放在这个
# 目录的 db/ 里（容器里是 /lab/db）。
#   setup.sh <库文件名> [附件包名]            装 2.0 这台（TAG 可改版本）
#   V=old setup.sh <库文件名> [附件包名]      装 0.2.36 那台
set -eu
cd "$(dirname "$0")"
dump=$1 att=${2:-}
tag=${TAG:-v2.0.0-alpha.1}; [ "${V:-}" = old ] && tag=v0.2.36
test -f "db/$dump"
./lab up big
./lab in sh /rel/$tag/deploy/install.sh $tag >/dev/null
./lab in systemctl stop imbo-server
./lab in bash -s -- "/lab/db/$dump" "${att:+/lab/db/$att}" <<'EOS'
set -e
su postgres -c "psql -q -c 'DROP DATABASE IF EXISTS imbo' -c 'CREATE DATABASE imbo OWNER imbo'"
su postgres -c "pg_restore -d imbo --no-owner --role=imbo -j 4 '$1'" 2>&1 | tail -3
su postgres -c "psql -d imbo -q -c ANALYZE"
if [ -n "$2" ]; then tar xf "$2" -C /var/lib/imbo; chown -R imbo:imbo /var/lib/imbo/files; du -sh /var/lib/imbo/files; fi
EOS
./lab in systemctl start imbo-server
# 冷起来的第一次查健康要几秒（它要算近 1 小时送达的 95 分位），所以等得久一点。
for i in $(seq 1 60); do
  ./lab in curl -fsS --max-time 20 http://127.0.0.1:8080/v1/health >/dev/null 2>&1 && break
  [ $i = 60 ] && { echo "服务端没起来，看 /var/log/imbo-server.log"; exit 1; }
  sleep 2
done
./lab in bash -s <<'EOS'
su postgres -c "psql -d imbo -Atc \"SELECT (SELECT count(*) FROM accounts) || ' 个账号，' ||
  (SELECT count(*) FROM messages) || ' 条消息，' || (SELECT count(*) FROM conversations) || ' 个会话，' ||
  (SELECT count(*) FROM deliveries) || ' 份送达，迁移到 ' || (SELECT max(version) FROM _sqlx_migrations) ||
  '，库 ' || pg_size_pretty(pg_database_size('imbo'))\""
curl -fsS http://127.0.0.1:8080/v1/health
EOS
echo
