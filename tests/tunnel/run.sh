#!/bin/sh
# Two Geese peers, and a third nobody admitted, on a real WireGuard
# tunnel in containers. It checks what the in-process tests cannot: that
# the kernel's WireGuard, and nothing a request says, decides who reads.
#
#   tests/tunnel/run.sh
#
# Needs Docker with Compose, and a kernel with WireGuard (Linux 5.6 or
# later; `sudo modprobe wireguard` if it is not loaded). Each container
# has an interface of its own, and the containers, their network and
# their volume are removed at the end. What stays on the machine is in
# Docker: the image built here (geese-tunnel-test) and the base images
# it pulled.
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

# the notes the reader has held, in order
held() { said reader | grep -E '^HOLDS [0-9]+' | cut -d' ' -f2; }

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
first=$(held | head -n 1)
seconds=30
until [ "$(held | tail -n 1)" -ge $((first + 2)) ]; do
    seconds=$((seconds - 1))
    if [ "$seconds" -le 0 ]; then
        echo "FAILED: the reader did not keep up past note $first"
        exit 1
    fi
    sleep 1
done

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
# what the reader says from here on. It may have said TROUBLE once
# already, at the start, before its tunnel was up
before=$(said reader | wc -l)
since() { said reader | tail -n +$((before + 1)); }
compose exec -T host touch /shared/evict
until_said host '^evicted the reader at [0-9]+' 30
at=$(said host | grep -E '^evicted the reader at' | cut -d' ' -f5)
seconds=60
until since | grep -q '^TROUBLE'; do
    seconds=$((seconds - 1))
    if [ "$seconds" -le 0 ]; then
        echo "FAILED: the reader never noticed it was cut off"
        exit 1
    fi
    sleep 1
done
sleep 8
last=$(held | tail -n 1)
if [ "$last" -gt "$at" ]; then
    echo "FAILED: the reader held note $last, written after it was evicted at $at"
    exit 1
fi
if since | sed -n '/^TROUBLE/,$p' | grep -q '^HOLDS'; then
    echo "FAILED: the reader read again after it was cut off"
    exit 1
fi
# asked first and looked at after, so that a `wg` that fails stops the
# script and is never read as "no peers"
peers=$(compose exec -T host wg show wg0 peers)
if [ -n "$peers" ]; then
    echo "FAILED: the host's interface still has a peer: $peers"
    exit 1
fi

echo "passed: the reader read to note $last and was evicted at $at; the stranger read nothing"
