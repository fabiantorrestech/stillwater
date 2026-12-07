#!/bin/sh
# Assemble the browser extension for each browser into extension/dist/.
#   extension/dist/chromium/   (unpacked, MV3)    extension/dist/stillwater-chromium.zip
#   extension/dist/firefox/    (unpacked, MV2)    extension/dist/stillwater-firefox.xpi (unsigned)
# The Chromium manifest gets the public key from keys/extension.pub.b64 if
# present, which pins the extension id.
set -eu
cd "$(dirname "$0")/.."
case "${1:-}" in /*|"") ;; *) echo "output dir must be absolute" >&2; exit 1 ;; esac
out="${1:-extension/dist}"
rm -rf "$out"
for b in chromium firefox; do
  d="$out/$b"
  mkdir -p "$d/pages" "$d/icons"
  cp extension/src/background.js extension/src/content.js "$d/"
  cp extension/pages/* "$d/pages/"
  cp extension/icons/*.png "$d/icons/"
  cp "extension/manifests/$b.json" "$d/manifest.json"
done
if [ -f keys/extension.pub.b64 ]; then
  python3 - "$out/chromium/manifest.json" "$(cat keys/extension.pub.b64)" <<'PY'
import json, sys
p, key = sys.argv[1], sys.argv[2]
m = json.load(open(p))
m["key"] = key
json.dump(m, open(p, "w"), indent=2)
PY
fi
python3 -c "import shutil,sys; shutil.make_archive(sys.argv[1]+'/stillwater-chromium', 'zip', sys.argv[1]+'/chromium')" "$out"
python3 -c "import shutil,sys; shutil.make_archive(sys.argv[1]+'/stillwater-firefox', 'zip', sys.argv[1]+'/firefox')" "$out"
mv -f "$out/stillwater-firefox.zip" "$out/stillwater-firefox.xpi"
echo "built $out/chromium, $out/firefox and archives"
