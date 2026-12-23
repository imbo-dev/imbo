# 照 deploy/provision.sh 的样子搭一台：Ubuntu 24.04 arm64、PostgreSQL 18、imbo 用户和目录。
# systemctl、curl、aws、journalctl 换成 shim/ 里的替身，install.sh 就能一字不改地跑。
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y curl ca-certificates gnupg jq procps python3 python3-aiohttp python3-psycopg faketime sysstat fio >/dev/null \
 && install -d /usr/share/postgresql-common/pgdg \
 && curl -fsSL -o /usr/share/postgresql-common/pgdg/apt.postgresql.org.asc https://www.postgresql.org/media/keys/ACCC4CF8.asc \
 && echo "deb [signed-by=/usr/share/postgresql-common/pgdg/apt.postgresql.org.asc] https://apt.postgresql.org/pub/repos/apt noble-pgdg main" > /etc/apt/sources.list.d/pgdg.list \
 && apt-get update && apt-get install -y postgresql-18 >/dev/null
RUN useradd --system --home-dir /var/lib/imbo --create-home --shell /usr/sbin/nologin imbo \
 && install -d -o imbo -g imbo /var/lib/imbo && install -d /opt/imbo/releases /s3 && install -d -m 0750 -o root -g imbo /etc/imbo
COPY shim/ /usr/local/sbin/
ENV PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
CMD ["/usr/local/sbin/boot"]
