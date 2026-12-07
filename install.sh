#!/bin/sh
# Install or upgrade Stillwater. Build first as your normal user:
#     cargo build --release
# then run:
#     sudo ./install.sh            (add --update-lists to refresh the complete adult list)
set -eu

die() { echo "install: $*" >&2; exit 1; }
[ "$(id -u)" -eq 0 ] || die "run with sudo: sudo ./install.sh"
cd "$(dirname "$0")"

OWNER_UID="${SUDO_UID:-}"
[ -n "$OWNER_UID" ] && [ "$OWNER_UID" -ne 0 ] || die "run through sudo from your own account so Stillwater knows who owns it"

UPDATE_LISTS=0
DEV=0
for a in "$@"; do
  case "$a" in
    --update-lists) UPDATE_LISTS=1 ;;
    --dev) DEV=1 ;;
    *) die "unknown option $a" ;;
  esac
done

for b in stillwaterd stillwaterctl stillwater-watch stillwater-vision; do
  [ -x "target/release/$b" ] || die "target/release/$b not found; run 'cargo build --release' as your normal user first"
done

PREFIX=/usr/local
SHARE=$PREFIX/share/stillwater

echo "Installing binaries"
install -d -m 755 "$PREFIX/sbin" "$PREFIX/bin"
install -m 755 -o root -g root target/release/stillwaterd "$PREFIX/sbin/stillwaterd.new"
mv -f "$PREFIX/sbin/stillwaterd.new" "$PREFIX/sbin/stillwaterd"
install -m 755 -o root -g root target/release/stillwaterctl "$PREFIX/bin/stillwaterctl"

echo "Installing the window and panel icon"
# Into a new folder, then swapped in at once: the panel icon restarts
# itself when the files change and must never see half of them.
rm -rf "$PREFIX/lib/stillwater/ui.new"
install -d -m 755 "$PREFIX/lib/stillwater/ui.new/stillwater_ui"
install -m 644 ui/stillwater_ui/*.py "$PREFIX/lib/stillwater/ui.new/stillwater_ui/"
rm -rf "$PREFIX/lib/stillwater/ui.old"
[ -d "$PREFIX/lib/stillwater/ui" ] && mv "$PREFIX/lib/stillwater/ui" "$PREFIX/lib/stillwater/ui.old"
mv "$PREFIX/lib/stillwater/ui.new" "$PREFIX/lib/stillwater/ui"
rm -rf "$PREFIX/lib/stillwater/ui.old"
install -m 755 ui/stillwater-ui "$PREFIX/bin/stillwater-ui"
install -m 755 ui/stillwater-writer "$PREFIX/bin/stillwater-writer"
install -d -m 755 "$PREFIX/share/applications" "$PREFIX/share/icons/hicolor/scalable/apps" /etc/xdg/autostart
install -m 644 system/desktop/stillwater.desktop "$PREFIX/share/applications/stillwater.desktop"
install -m 644 system/desktop/stillwater-writer.desktop "$PREFIX/share/applications/stillwater-writer.desktop"
install -m 644 system/desktop/stillwater.svg "$PREFIX/share/icons/hicolor/scalable/apps/stillwater.svg"
install -m 644 system/desktop/stillwater-ui-autostart.desktop /etc/xdg/autostart/stillwater-ui.desktop
gtk-update-icon-cache -q "$PREFIX/share/icons/hicolor" 2>/dev/null || true
install -d -m 755 "$PREFIX/libexec/stillwater"
install -m 755 -o root -g root target/release/stillwater-watch "$PREFIX/libexec/stillwater/stillwater-watch.new"
mv -f "$PREFIX/libexec/stillwater/stillwater-watch.new" "$PREFIX/libexec/stillwater/stillwater-watch"
install -m 755 -o root -g root target/release/stillwater-vision "$PREFIX/libexec/stillwater/stillwater-vision.new"
mv -f "$PREFIX/libexec/stillwater/stillwater-vision.new" "$PREFIX/libexec/stillwater/stillwater-vision"
install -m 755 -o root -g root system/nuclear/admin-gate "$PREFIX/libexec/stillwater/admin-gate.new"
mv -f "$PREFIX/libexec/stillwater/admin-gate.new" "$PREFIX/libexec/stillwater/admin-gate"
install -d -m 755 /var/lib/stillwater-gate

echo "Creating the stillwater system user"
if ! getent passwd stillwater >/dev/null; then
  useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --user-group stillwater
fi

echo "Packing the browser extension"
EXT=/etc/stillwater/extension
install -d -m 755 /etc/stillwater "$EXT"
install -d -m 700 /var/lib/stillwater
BUILD=$(mktemp -d)
trap 'rm -rf "$BUILD"' EXIT
sh scripts/build-extension.sh "$BUILD" >/dev/null
python3 scripts/pack-crx.py --src "$BUILD/chromium" --key /var/lib/stillwater/extension-key.pem --out "$BUILD/packed" --host-dir "$EXT"
for f in stillwater.crx extension-id updates-host.xml updates-flatpak.xml; do
  install -m 644 "$BUILD/packed/$f" "$EXT/$f"
done
install -m 644 "$BUILD/stillwater-firefox.xpi" "$EXT/stillwater-firefox-unsigned.xpi"
# Unpacked copy for loading by hand (developer mode) if force-install fails.
install -d -m 755 "$SHARE"
rm -rf "$SHARE/extension-unpacked"
cp -r "$BUILD/chromium" "$SHARE/extension-unpacked"
chmod -R a+rX "$SHARE/extension-unpacked"
if [ -f extension/stillwater-firefox-signed.xpi ]; then
  install -m 644 extension/stillwater-firefox-signed.xpi "$EXT/stillwater-firefox-signed.xpi"
fi
[ -f /etc/stillwater/vision-api-key ] || install -m 600 /dev/null /etc/stillwater/vision-api-key
if [ "$DEV" -eq 1 ]; then touch /etc/stillwater/dev-mode; else rm -f /etc/stillwater/dev-mode; fi
# Brave (Flatpak) only links policy folders that exist when it starts.
install -d -m 755 /etc/brave/policies/managed

echo "Installing preset lists"
install -d -m 755 "$SHARE/presets" "$PREFIX/share/doc/stillwater"
install -m 644 data/presets/*.txt "$SHARE/presets/"
install -d -m 755 "$SHARE/templates"
install -m 644 data/templates/*.json "$SHARE/templates/"
if [ ! -s "$SHARE/models/nsfw/model.onnx" ]; then
  if ! sh scripts/fetch-model.sh "$SHARE/models/nsfw"; then
    echo "install: warning: could not download the image model; the local image filter will not work" >&2
  fi
fi
install -d -m 755 "$SHARE/packs"
install -m 644 data/packs/*.json "$SHARE/packs/"
if [ "$UPDATE_LISTS" -eq 1 ] || [ ! -s "$SHARE/presets/adult-mega.txt" ]; then
  if ! sh scripts/fetch-adult-list.sh "$SHARE/presets/adult-mega.txt"; then
    echo "install: note: could not download the complete adult list now; stillwaterd will fetch it once online" >&2
  fi
fi
install -m 644 README.md "$PREFIX/share/doc/stillwater/README.md" 2>/dev/null || true
for d in docs/*.md; do [ -f "$d" ] && install -m 644 "$d" "$PREFIX/share/doc/stillwater/"; done

echo "Installing the service (owner uid $OWNER_UID)"
sed "s/@OWNER_UID@/$OWNER_UID/" system/systemd/stillwaterd.service.in > /etc/systemd/system/stillwaterd.service
chmod 644 /etc/systemd/system/stillwaterd.service
install -m 644 system/systemd/stillwater-watch.service /etc/systemd/system/stillwater-watch.service
install -m 644 system/systemd/stillwater-vision.service /etc/systemd/system/stillwater-vision.service
install -m 644 system/systemd/stillwater-failsafe.service /etc/systemd/system/stillwater-failsafe.service
install -m 644 system/systemd/stillwater-failsafe.timer /etc/systemd/system/stillwater-failsafe.timer
systemctl daemon-reload
systemctl enable stillwaterd.service stillwater-watch.service stillwater-vision.service >/dev/null
systemctl enable --now stillwater-failsafe.timer >/dev/null
systemctl restart stillwaterd.service
systemctl restart stillwater-watch.service stillwater-vision.service

# Wait for the socket.
i=0
while [ ! -S /run/stillwater/ctl.sock ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
if "$PREFIX/bin/stillwaterctl" status >/dev/null 2>&1; then
  echo "Stillwater is running. Open it from the menu (Stillwater) or try:"
  echo "  stillwaterctl block reddit.com --for 30m --lock none"
  echo
  echo "Browser extension (id $(cat $EXT/extension-id)):"
  echo "  Restart Brave: it installs Stillwater by policy (check brave://policy)."
  echo "  Private windows are turned off by default, so Brave hides 'Allow in Incognito'. Only if you"
  echo "  allow private windows in Settings: brave://extensions -> Stillwater -> Details -> 'Allow in Incognito'."
  echo "  If it does not appear, enable developer mode and 'Load unpacked': $SHARE/extension-unpacked"
  if [ ! -f "$EXT/stillwater-firefox-signed.xpi" ]; then
    echo "  Firefox: the extension needs Mozilla signing first (scripts/sign-firefox.sh); hosts blocking works meanwhile."
  fi
else
  echo "install: the daemon did not answer; see: journalctl -u stillwaterd -n 50" >&2
  exit 1
fi
