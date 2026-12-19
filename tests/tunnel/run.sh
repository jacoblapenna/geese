#!/bin/sh
# Two Geese peers, and a third nobody admitted, on a real WireGuard
# tunnel in containers. It checks what the in-process tests cannot: that
# the kernel's WireGuard, and nothing a request says, decides who reads.
#
#   tests/tunnel/run.sh
#
# Needs Docker with Compose, and a kernel with WireGuard (Linux 5.6 or
# later; `sudo modprobe wireguard` if it is not loaded). Nothing is
# changed on the machine itself: each container has an interface of its
# own, and everything is removed at the end.
set -eu
cd "$(dirname "$0")"

compose() { docker compose -f compose.yml "$@"; }
said() { compose logs --no-log-prefix "$1" 2>/dev/null; }
finish() {
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "--- what each peer said ---"
        compose logs 2>/dev/null || true
    fi
    compose down --volumes --remove-orphans >/dev/null 2>&1 || true
    exit "$status"
}
trap finish EXIT

# wait until a peer has said a line matching a pattern
until_said() {
    peer=$1 pattern=$2 seconds=$3
    while [ "$seconds" -gt 0 ]; do
        if said "$peer" | grep -Eq -- "$pattern"; then
            return 0
        fi
        sleep 1
        seconds=$((seconds - 1))
    done
    echo "FAILED: $peer never said: $pattern"
    return 1
}

compose down --volumes --remove-orphans >/dev/null 2>&1 || true
compose up --build --detach

echo "1. the reader, admitted, reads the desk through the tunnel"
until_said reader '^HOLDS [0-9]+' 90
first=$(said reader | grep -E '^HOLDS [0-9]+' | head -n 1 | cut -d' ' -f2)
until_said reader "^HOLDS $((first + 2))\$" 30

echo "2. the host listens on nothing outside the tunnel"
until_said stranger '^LAN refused' 30
until_said reader '^LAN refused' 30

echo "3. the stranger, with a tunnel nobody admitted, gets no answer"
until_said stranger '^TROUBLE' 60
if said stranger | grep -q '^HOLDS [0-9]'; then
    echo "FAILED: the stranger read the desk"
    exit 1
fi

echo "4. evicted, the reader is cut off and holds what it had"
compose exec -T host touch /shared/evict
until_said host '^evicted the reader at [0-9]+' 30
at=$(said host | grep -E '^evicted the reader at' | cut -d' ' -f5)
until_said reader '^TROUBLE' 60
sleep 8
last=$(said reader | grep -E '^HOLDS [0-9]+' | tail -n 1 | cut -d' ' -f2)
if [ "$last" -gt "$at" ]; then
    echo "FAILED: the reader held note $last, written after it was evicted at $at"
    exit 1
fi
if said reader | sed -n '/^TROUBLE/,$p' | grep -q '^HOLDS'; then
    echo "FAILED: the reader read again after it was cut off"
    exit 1
fi
if compose exec -T host wg show wg0 peers | grep -q .; then
    echo "FAILED: the host's interface still has a peer"
    exit 1
fi

echo "passed: the reader read to note $last and was evicted at $at; the stranger read nothing"
