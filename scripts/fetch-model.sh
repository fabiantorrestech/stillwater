#!/bin/sh
# Download the local image-filter model (Marqo nsfw-image-detection-384,
# Apache-2.0, ONNX conversion, 22 MB) and check its SHA-256.
#   scripts/fetch-model.sh DEST_DIR
set -eu
dest="${1:?usage: fetch-model.sh DEST_DIR}"
rev=8edc47eedf74b30fd379673bc202fe3b754b1538
sum=e9350e576608afe4b57a089ffeb0ebafa1389cdcea4882dd61df28c45f1c24d2
url="https://huggingface.co/KanariKanaru/nsfw-image-detection-384-onnx/resolve/$rev/model.onnx"
mkdir -p "$dest"
tmp="$dest/model.onnx.part"
curl -fsSL --retry 3 -o "$tmp" "$url"
echo "$sum  $tmp" | sha256sum -c --quiet - || { rm -f "$tmp"; echo "model checksum mismatch" >&2; exit 1; }
mv -f "$tmp" "$dest/model.onnx"
cat > "$dest/model.json" <<'JSON'
{
  "name": "Marqo nsfw-image-detection-384 (ViT-tiny, Apache-2.0)",
  "file": "model.onnx",
  "size": 384,
  "mean": [0.5, 0.5, 0.5],
  "std": [0.5, 0.5, 0.5],
  "labels": ["nsfw", "safe"],
  "unsafe_labels": ["nsfw"]
}
JSON
echo "model installed in $dest"
