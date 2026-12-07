#!/usr/bin/env bash
# A practice copy of Stillwater for testing, loaded with the bank of test
# rules (testing/rules-bank.json). It never touches your real Stillwater:
# its own settings folder, socket and hosts file in a temporary folder, no
# system changes, no downloads, and apps are never closed. Everything is
# deleted when it stops.
#
#   scripts/sandbox.sh            # start it, load the rules, open the window
#   scripts/sandbox.sh --no-ui    # just the daemon; prints how to reach it
#   scripts/sandbox.sh --empty    # without the test rules
#
# Ctrl+C stops it and cleans up.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
ui=1
load=1
for a in "$@"; do
    case "$a" in
        --no-ui) ui=0 ;;
        --empty) load=0 ;;
        *) echo "unknown option $a" >&2; exit 2 ;;
    esac
done

cargo build --quiet --manifest-path "$root/Cargo.toml" -p stillwater-daemon -p stillwater-ctl
dir="$(mktemp -d "${TMPDIR:-/tmp}/stillwater-sandbox.XXXXXX")"
pid=""
cleanup() {
    [ -n "$pid" ] && kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null || true
    rm -rf "$dir"
}
trap cleanup EXIT INT TERM

mkdir -p "$dir/state" "$dir/run" "$dir/lists" "$dir/config"
printf '127.0.0.1 localhost\n' > "$dir/hosts"
"$root/target/debug/stillwaterd" --sandbox --stderr \
    --owner-uid "$(id -u)" \
    --state-dir "$dir/state" --run-dir "$dir/run" --lists-dir "$dir/lists" \
    --data-dir "$root/data" --hosts "$dir/hosts" \
    --watcher-user stillwater-sandbox-nobody \
    2> "$dir/daemon.log" &
pid=$!
export STILLWATER_SOCKET="$dir/run/ctl.sock"
for _ in $(seq 50); do [ -S "$STILLWATER_SOCKET" ] && break; sleep 0.1; done
if [ ! -S "$STILLWATER_SOCKET" ]; then
    echo "the sandbox daemon did not start:" >&2
    cat "$dir/daemon.log" >&2
    exit 1
fi
if [ "$load" = 1 ]; then
    python3 "$root/testing/bank.py" load || echo "(some test rules were refused; see above)"
fi
echo
echo "Sandbox running in $dir"
echo "  STILLWATER_SOCKET=$STILLWATER_SOCKET"
echo "  stillwaterctl:  $root/target/debug/stillwaterctl --socket $STILLWATER_SOCKET status"
echo "  daemon log:     $dir/daemon.log"
if [ "$ui" = 1 ]; then
    # Its own config folder, so the window's preferences stay separate too.
    XDG_CONFIG_HOME="$dir/config" STILLWATER_UI_PATH="$root/ui" STILLWATER_DATA_DIR="$root/data" \
        python3 -c 'import sys; sys.path.insert(0, sys.argv[1]); from stillwater_ui.app import main; sys.exit(main())' "$root/ui" || true
else
    echo "Ctrl+C to stop."
    wait "$pid"
fi
