#!/bin/sh
# Ask Apple whether the certificate that signs the macOS releases is still good. Apple revokes a Developer ID
# certificate when it suspects the software signed with it, and macOS then kills every program it signed.
#   scripts/cert-status.sh [<pem: the certificate, then the intermediate that issued it>]
# Prints "good" and exits 0. Any other status, or no answer from Apple in three tries, exits 1.
set -eu
CERTS=${1:-$(cd "$(dirname "$0")" && pwd)/developer-id.pem}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
awk -v d="$work" '/BEGIN CERTIFICATE/ { n++ } n { print > (d "/" n ".pem") }' "$CERTS"
[ -s "$work/2.pem" ] || { echo "$CERTS needs the certificate and the intermediate that issued it" >&2; exit 2; }
url=$(openssl x509 -in "$work/1.pem" -noout -ocsp_uri)

for try in 1 2 3; do
  answer=$(openssl ocsp -issuer "$work/2.pem" -cert "$work/1.pem" -url "$url" -noverify 2> /dev/null || true)
  case "$answer" in
    *": good"*) echo good; exit 0 ;;
    *": revoked"* | *": unknown"*) echo "$CERTS: ${answer#*: }" >&2; exit 1 ;;
  esac
  [ "$try" = 3 ] || sleep 5
done
echo "$CERTS: no answer from $url" >&2
exit 1
