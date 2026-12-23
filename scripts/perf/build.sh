#!/bin/bash
# 把 src/ 里的源码编成 Linux arm64 的正式包，放进 rel-fix/，量「改后」那版用。
#   build.sh fetch    先把编译器镜像和依赖下好（只下载，不占处理器，白天跑）
#   build.sh          离线编，编完打包
# SRC、PKG 换源码目录和放包的目录（缺省 src、rel-fix），BUILD_CPUS 限几个核。
# 编译要占满虚拟机的 4 个核和 3 GB 内存，所以先停掉 lab 的容器，只在没人用的时候编。
set -eu
cd "$(dirname "$0")"
export PATH=/opt/homebrew/bin:$PATH DOCKER_CONTEXT=colima-imbo-perf
tag=v2.0.0-alpha.1      # install.sh 要求它和程序自己报的版本号一致
src=${SRC:-src} pkg=${PKG:-rel-fix}
rust() {
  docker run --rm ${BUILD_CPUS:+--cpus $BUILD_CPUS} -v "$PWD/$src":/src:ro -v imbo-pf-cargo:/usr/local/cargo/registry -v imbo-pf-target:/target \
    -v "$PWD/$pkg":/rel -e CARGO_TARGET_DIR=/target -e CARGO_HTTP_MULTIPLEXING=false -e CARGO_NET_RETRY=5 -w /src rust:1-bookworm "$@"
}
mkdir -p "$pkg/$tag"
if [ "${1:-}" = fetch ]; then rust cargo fetch --locked --target aarch64-unknown-linux-gnu; exit; fi
# 几份源码共用一个 target，cargo 只看文件时间，不碰一下会把上一份的程序当成这份的。
find "$src" -name '*.rs' -exec touch {} +
rust timeout 2400 cargo build --release --locked --offline -p imbo-server
rust sh -c "tar -czf /rel/$tag/imbo-server-linux-arm64.tar.gz -C /target/release imbo-server"
# 迁移是编进程序里的，只加迁移文件时 cargo 不一定重编：逐个对一遍，少一个就算没编出来。
python3 - "$src/imbo-server/migrations" "$pkg/$tag/imbo-server-linux-arm64.tar.gz" <<'PY'
import pathlib, sys, tarfile
program = tarfile.open(sys.argv[2]).extractfile("imbo-server").read()
gone = [f.name for f in sorted(pathlib.Path(sys.argv[1]).glob("*.sql")) if f.read_bytes() not in program]
sys.exit("程序里没有这几个迁移：" + " ".join(gone) if gone else 0)
PY
rm -rf "$pkg/$tag/deploy"; cp -R "$src/deploy" "$pkg/$tag/deploy"
(cd "$pkg/$tag" && shasum -a 256 imbo-server-linux-arm64.tar.gz > checksums.txt && ls -la)
