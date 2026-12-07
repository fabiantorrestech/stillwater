#!/bin/sh
# Get the Firefox extension signed by Mozilla as an unlisted add-on, so
# Firefox's policy can force-install it. Needs Node.js (npx) and an API key
# from https://addons.mozilla.org/developers/addon/api/key/ :
#     export WEB_EXT_API_KEY=user:... WEB_EXT_API_SECRET=...
#     scripts/sign-firefox.sh
# Writes extension/stillwater-firefox-signed.xpi; then run sudo ./install.sh.
# Every change to the extension needs a new version number and re-signing.
set -eu
cd "$(dirname "$0")/.."
[ -n "${WEB_EXT_API_KEY:-}" ] && [ -n "${WEB_EXT_API_SECRET:-}" ] || { echo "set WEB_EXT_API_KEY and WEB_EXT_API_SECRET" >&2; exit 1; }
command -v npx >/dev/null || { echo "needs Node.js: sudo apt install nodejs npm" >&2; exit 1; }
sh scripts/build-extension.sh >/dev/null
out=$(mktemp -d)
npx --yes web-ext@8 sign --channel unlisted --source-dir extension/dist/firefox --artifacts-dir "$out"
xpi=$(ls "$out"/*.xpi | head -n1)
cp "$xpi" extension/stillwater-firefox-signed.xpi
rm -rf "$out"
echo "signed: extension/stillwater-firefox-signed.xpi"
