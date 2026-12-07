#!/bin/sh
# Remove Stillwater. Refuses while locked blocks or the protection lock are
# in force (the daemon decides). Your settings are kept in
# /var/lib/stillwater unless you pass --purge.
set -eu

die() { echo "uninstall: $*" >&2; exit 1; }
[ "$(id -u)" -eq 0 ] || die "run with sudo: sudo ./uninstall.sh"

PURGE=0
[ "${1:-}" = "--purge" ] && PURGE=1

# Always ask the daemon, starting it if someone stopped it first.
if [ -f /etc/systemd/system/stillwaterd.service ]; then
  systemctl start stillwaterd.service 2>/dev/null || true
  i=0
  while [ ! -S /run/stillwater/ctl.sock ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
  /usr/local/bin/stillwaterctl can-uninstall || die "not allowed right now (see above)"
fi

systemctl disable --now stillwater-vision.service stillwater-watch.service stillwaterd.service 2>/dev/null || true
[ -x /usr/local/sbin/stillwaterd ] && /usr/local/sbin/stillwaterd --owner-uid 0 --remove-system-config --stderr || true
systemctl disable --now stillwater-failsafe.timer 2>/dev/null || true
rm -f /etc/systemd/system/stillwater-failsafe.service /etc/systemd/system/stillwater-failsafe.timer
rm -rf /var/lib/stillwater-gate /var/lib/stillwater-lists
rm -f /etc/systemd/system/stillwaterd.service /etc/systemd/system/stillwater-watch.service /etc/systemd/system/stillwater-vision.service
systemctl daemon-reload

# Remove the managed section from /etc/hosts.
if grep -q '^# BEGIN stillwater' /etc/hosts; then
  tmp=$(mktemp /etc/.hosts.XXXXXX)
  sed '/^# BEGIN stillwater/,/^# END stillwater$/d' /etc/hosts > "$tmp"
  chmod 644 "$tmp"
  mv -f "$tmp" /etc/hosts
fi

rm -f /usr/local/sbin/stillwaterd /usr/local/bin/stillwaterctl
rm -rf /usr/local/libexec/stillwater /etc/stillwater /usr/local/lib/stillwater
rm -f /usr/local/bin/stillwater-ui /usr/local/bin/stillwater-writer /usr/local/share/applications/stillwater.desktop /usr/local/share/applications/stillwater-writer.desktop /etc/xdg/autostart/stillwater-ui.desktop
rm -f /usr/local/share/icons/hicolor/scalable/apps/stillwater.svg
getent passwd stillwater >/dev/null && userdel stillwater 2>/dev/null || true
rm -rf /usr/local/share/stillwater /usr/local/share/doc/stillwater
[ "$PURGE" -eq 1 ] && rm -rf /var/lib/stillwater /var/lib/stillwater-vision
echo "Stillwater removed.$([ "$PURGE" -eq 1 ] || echo ' Settings kept in /var/lib/stillwater (use --purge to delete).')"
