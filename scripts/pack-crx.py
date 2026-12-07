#!/usr/bin/env python3
"""Pack the Chromium build of the extension as a signed CRX3 file.

    pack-crx.py --src extension/dist/chromium --key KEY.pem --out DIR

Creates KEY.pem (RSA-2048) if it does not exist. Writes to DIR:
  stillwater.crx          the signed extension
  extension-id            its 32-letter Chromium id
  updates-host.xml        update manifest pointing at file:///etc/... (native browsers)
  updates-flatpak.xml     update manifest pointing at file:///run/host/etc/... (Flatpak browsers)
Uses the openssl command for key handling and signing.
"""
import argparse
import hashlib
import io
import json
import os
import struct
import subprocess
import sys
import zipfile


def varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | (0x80 if n else 0))
        if not n:
            return bytes(out)


def field(num: int, data: bytes) -> bytes:
    """Protobuf length-delimited field."""
    return varint((num << 3) | 2) + varint(len(data)) + data


def zip_dir(src: str) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for root, _, files in os.walk(src):
            for f in sorted(files):
                full = os.path.join(root, f)
                arc = os.path.relpath(full, src)
                info = zipfile.ZipInfo(arc, date_time=(2020, 1, 1, 0, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                info.external_attr = 0o644 << 16
                with open(full, "rb") as fh:
                    z.writestr(info, fh.read())
    return buf.getvalue()


def openssl(*args: str, data: bytes | None = None) -> bytes:
    return subprocess.run(["openssl", *args], input=data, capture_output=True, check=True).stdout


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", required=True)
    ap.add_argument("--key", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--host-dir", default="/etc/stillwater/extension")
    a = ap.parse_args()

    if not os.path.exists(a.key):
        old = os.umask(0o077)
        try:
            openssl("genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", a.key)
        finally:
            os.umask(old)
    pub_der = openssl("pkey", "-in", a.key, "-pubout", "-outform", "DER")
    crx_id = hashlib.sha256(pub_der).digest()[:16]
    ext_id = "".join(chr(ord("a") + int(c, 16)) for c in crx_id.hex())

    manifest = json.load(open(os.path.join(a.src, "manifest.json")))
    version = manifest["version"]
    payload = zip_dir(a.src)

    signed_data = field(1, crx_id)  # SignedData { bytes crx_id = 1; }
    to_sign = b"CRX3 SignedData\x00" + struct.pack("<I", len(signed_data)) + signed_data + payload
    sig_path = a.out + "/.sig-input"
    os.makedirs(a.out, exist_ok=True)
    signature = openssl("dgst", "-sha256", "-sign", a.key, data=to_sign)

    proof = field(1, pub_der) + field(2, signature)  # AsymmetricKeyProof
    header = field(2, proof) + field(10000, signed_data)  # CrxFileHeader
    crx = b"Cr24" + struct.pack("<II", 3, len(header)) + header + payload
    with open(os.path.join(a.out, "stillwater.crx"), "wb") as f:
        f.write(crx)
    with open(os.path.join(a.out, "extension-id"), "w") as f:
        f.write(ext_id + "\n")
    import base64
    with open(os.path.join(a.out, "extension.pub.b64"), "w") as f:
        f.write(base64.b64encode(pub_der).decode() + "\n")
    for name, base in (("updates-host.xml", a.host_dir), ("updates-flatpak.xml", "/run/host" + a.host_dir)):
        with open(os.path.join(a.out, name), "w") as f:
            f.write(
                "<?xml version='1.0' encoding='UTF-8'?>\n"
                "<gupdate xmlns='http://www.google.com/update2/response' protocol='2.0'>\n"
                f"  <app appid='{ext_id}'>\n"
                f"    <updatecheck codebase='file://{base}/stillwater.crx' version='{version}' />\n"
                "  </app>\n"
                "</gupdate>\n"
            )
    if os.path.exists(sig_path):
        os.remove(sig_path)
    print(f"packed {ext_id} v{version} into {a.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
