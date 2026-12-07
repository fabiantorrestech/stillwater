#!/bin/sh
# Download the complete adult-content list used by `preset:adult-mega`.
# stillwaterd keeps it up to date by itself (weekly, into
# /var/lib/stillwater-lists); this gives install.sh a first copy.
# Source: StevenBlack/hosts "porn-only" alternate (MIT licence; see its README for
# upstream list licences). Run by install.sh; safe to re-run to update.
set -eu
out="${1:-data/presets/adult-mega.txt}"
url="https://raw.githubusercontent.com/StevenBlack/hosts/master/alternates/porn-only/hosts"
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
curl -fsSL --max-time 120 "$url" -o "$tmp"
# Keep only "0.0.0.0 domain" lines, strip the address and comments.
{
  echo "# Adult content (complete) — generated $(date -u +%Y-%m-%d) from $url"
  echo "include:adult"
  awk '$1 == "0.0.0.0" && $2 != "0.0.0.0" { print $2 }' "$tmp" | sort -u
} > "$out.tmp"
lines=$(wc -l < "$out.tmp")
if [ "$lines" -lt 1000 ]; then
  echo "fetch-adult-list: only $lines lines, refusing to replace $out" >&2
  rm -f "$out.tmp"
  exit 1
fi
mv "$out.tmp" "$out"
echo "fetch-adult-list: wrote $((lines - 1)) domains to $out"
