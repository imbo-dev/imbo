#!/bin/sh
# Have Apple's notary service check signed macOS binaries and app bundles. A release goes out only when every one comes
# back Accepted: Apple revokes the Developer ID certificate of signed software it hasn't accepted. A bundle gets the
# ticket stapled on, so it opens without asking Apple.
#   IMBO_NOTARY_KEY=<App Store Connect API key, the .p8 text> IMBO_NOTARY_KEY_ID=<the key's ID> \
#   IMBO_NOTARY_ISSUER_ID=<the team's issuer ID> scripts/notarize-macos.sh <binary or .app>…
set -eu
[ $# -gt 0 ] || { echo "usage: $0 <binary or .app>…" >&2; exit 2; }
: "${IMBO_NOTARY_KEY:?set it to the App Store Connect API key, the .p8 text}"
: "${IMBO_NOTARY_KEY_ID:?set it to the ID of the key in IMBO_NOTARY_KEY}"
: "${IMBO_NOTARY_ISSUER_ID:?set it to the issuer ID of the team}"

umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
printf '%s\n' "$IMBO_NOTARY_KEY" > "$work/key.p8"
notary() {
  xcrun notarytool "$@" --key "$work/key.p8" --key-id "$IMBO_NOTARY_KEY_ID" --issuer "$IMBO_NOTARY_ISSUER_ID"
}

for bin in "$@"; do
  # The notary service takes an archive, not a bare binary or a bundle.
  rm -f "$work/imbo.zip"
  case "$bin" in
    *.app) ditto -c -k --keepParent "$bin" "$work/imbo.zip" ;;
    *) zip -qj "$work/imbo.zip" "$bin" ;;
  esac
  notary submit "$work/imbo.zip" --wait --timeout 60m --output-format json > "$work/answer.json" || true
  # plutil prints its own errors on stdout, so a failed read must not count as an answer.
  id=$(plutil -extract id raw -o - "$work/answer.json" 2> /dev/null) || id=""
  status=$(plutil -extract status raw -o - "$work/answer.json" 2> /dev/null) || status=""
  if [ "$status" = Accepted ]; then
    case "$bin" in *.app) xcrun stapler staple -q "$bin" ;; esac
    echo "notarized $bin"
    continue
  fi
  # Apple's log says why, such as status code 7000: the team isn't set up for notarization yet.
  [ -z "$id" ] || notary log "$id" >&2 || true
  echo "$bin: the notary service answered \"${status:-nothing}\", not Accepted; not releasing" >&2
  exit 1
done
