#!/usr/bin/env bash
# Runs the RDP engine end-to-end tests against a local FreeRDP shadow server
# (NLA with a throw-away SAM account, self-signed certificate) on an Xvfb
# display. Requires: Xvfb, freerdp-shadow-cli3, winpr-hash3 (Debian/Ubuntu
# packages: xvfb, freerdp3-shadow-x11, winpr3-utils).
#
# Only 127.0.0.1 is used. The password is random and lives for this run only.
set -euo pipefail

for tool in Xvfb freerdp-shadow-cli3 winpr-hash3; do
    command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done

display="${RM_TEST_DISPLAY:-:99}"
port="${RM_RDP_TEST_PORT:-33899}"
user="rmtest"
password="Rm-$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 20)-1"
work="$(mktemp -d)"
pids=()

cleanup() {
    for pid in "${pids[@]}"; do
        kill "$pid" 2>/dev/null || true
    done
    rm -rf "$work"
}
trap cleanup EXIT

winpr-hash3 -u "$user" -p "$password" -f sam > "$work/sam"

Xvfb "$display" -screen 0 1024x768x24 >"$work/xvfb.log" 2>&1 &
pids+=("$!")
sleep 1

DISPLAY="$display" freerdp-shadow-cli3 "/port:$port" /bind-address:127.0.0.1 \
    "/sam-file:$work/sam" /log-level:ERROR >"$work/shadow.log" 2>&1 &
pids+=("$!")

for _ in $(seq 1 50); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
        break
    fi
    sleep 0.2
done

RM_RDP_TEST_REQUIRED=1 \
RM_RDP_TEST_PORT="$port" \
RM_RDP_TEST_USER="$user" \
RM_RDP_TEST_PASSWORD="$password" \
    cargo test -p pearl-rdp-engine --test shadow_e2e -- --test-threads=1 "$@"
