#!/bin/sh
# Build release packages into crates/dist: imbo-<platform>.tar.gz,
# checksums.txt, install.sh, install.ps1 and version, laid out like a GitHub
# release.
#   scripts/package.sh                 # this computer's platform
#   scripts/package.sh <target> <platform> [<target> <platform> …]
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
DIST="$ROOT/dist"
mkdir -p "$DIST"

host_platform() {
  os=$(uname -s); arch=$(uname -m)
  case "$os" in Darwin) os=macos ;; Linux) os=linux ;; esac
  case "$arch" in arm64 | aarch64) arch=aarch64 ;; x86_64 | amd64) arch=x86_64 ;; esac
  echo "$os-$arch"
}

pack() { # <folder of the binaries> <platform>
  stage=$(mktemp -d)
  case "$2" in windows-*) set -- "$@" imbo.exe imbo-background.exe ;; *) set -- "$@" imbo ;; esac
  dir=$1 platform=$2
  shift 2
  for f in "$@"; do
    cp "$dir/$f" "$stage/$f"
    chmod 755 "$stage/$f"
  done
  tar -czf "$DIST/imbo-$platform.tar.gz" -C "$stage" "$@"
  rm -rf "$stage"
  echo "packed imbo-$platform.tar.gz"
}

if [ $# -eq 0 ]; then
  cargo build --release -p imbo
  pack target/release "$(host_platform)"
else
  while [ $# -ge 2 ]; do
    case "$2" in windows-*) features=background ;; *) features= ;; esac
    cargo build --release -p imbo --features "$features" --target "$1"
    pack "target/$1/release" "$2"
    shift 2
  done
fi

cp install.sh install.ps1 "$DIST/"
sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1 > "$DIST/version"
cd "$DIST"
if command -v shasum >/dev/null 2>&1; then
  shasum -a 256 imbo-*.tar.gz > checksums.txt
else
  sha256sum imbo-*.tar.gz > checksums.txt
fi
cat checksums.txt
