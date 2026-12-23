#!/bin/bash
# 把 src/ 里的源码编成 Linux arm64 的正式包，放进 rel-fix/，量「改后」那版用。
#   build.sh fetch    先把编译器镜像和依赖下好（只下载，不占处理器，白天跑）
#   build.sh          离线编，编完打包
# 编译要占满虚拟机的 4 个核和 3 GB 内存，所以先停掉 lab 的容器，只在没人用的时候编。
set -eu
cd "$(dirname "$0")"
export PATH=/opt/homebrew/bin:$PATH DOCKER_CONTEXT=colima-imbo-perf
tag=v2.0.0-alpha.1      # install.sh 要求它和程序自己报的版本号一致
rust() {
  docker run --rm -v "$PWD/src":/src:ro -v imbo-pf-cargo:/usr/local/cargo/registry -v imbo-pf-target:/target \
    -v "$PWD/rel-fix":/rel -e CARGO_TARGET_DIR=/target -e CARGO_HTTP_MULTIPLEXING=false -e CARGO_NET_RETRY=5 -w /src rust:1-bookworm "$@"
}
mkdir -p rel-fix/$tag
if [ "${1:-}" = fetch ]; then rust cargo fetch --locked --target aarch64-unknown-linux-gnu; exit; fi
rust timeout 2400 cargo build --release --locked --offline -p imbo-server
rust sh -c "tar -czf /rel/$tag/imbo-server-linux-arm64.tar.gz -C /target/release imbo-server"
rm -rf "rel-fix/$tag/deploy"; cp -R src/deploy "rel-fix/$tag/deploy"
(cd rel-fix/$tag && shasum -a 256 imbo-server-linux-arm64.tar.gz > checksums.txt && ls -la)
