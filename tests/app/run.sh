#!/bin/sh
# The app's peer, run on this machine with no privilege, against a
# model peer and a service peer in containers on the kernel's WireGuard.
# It does what a user does in the app: connect each peer on its own
# page, say what a service may do, ask, approve the call, read the
# answer, walk it back, block the tool, and add a service: a real MCP
# server from PyPI, which the app starts in a container of its own.
# Then the app from its first start, with nothing there: it adds a
# model, whose API the test serves on this machine, and reads an answer.
#
#   tests/app/run.sh
#
# Needs Docker with Compose, a Rust toolchain, and a kernel with
# WireGuard (Linux 5.6 or later; `sudo modprobe wireguard` if it is not
# loaded). The containers and their networks are removed at the end.
# What stays on the machine is in Docker: the images built here
# (geese-install-test, geese-standin:python, geese-standin:model) and the base images pulled.
set -eu
cd "$(dirname "$0")"

compose() { docker compose -f compose.yml "$@"; }
finish() {
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "--- what each peer said ---"
        compose logs 2>/dev/null || true
    fi
    compose down --volumes --remove-orphans >/dev/null 2>&1 || true
    gone
    exit "$status"
}
# the service the app adds in the test: its container, network and state
gone() {
    docker rm --force --volumes geese-apptest-time >/dev/null 2>&1 || true
    docker network rm geese-apptest-time >/dev/null 2>&1 || true
    docker volume rm geese-apptest-time >/dev/null 2>&1 || true
    docker rm --force --volumes geese-apptest-model >/dev/null 2>&1 || true
    docker network rm geese-apptest-model >/dev/null 2>&1 || true
    docker volume rm geese-apptest-model >/dev/null 2>&1 || true
}
trap finish EXIT

compose down --volumes --remove-orphans >/dev/null 2>&1 || true
gone
# the image the app starts an added service from
docker build --quiet --target standin-python --tag geese-standin:python ../..
# and the one it starts an added model's peer from
docker build --quiet --target standin --tag geese-standin:model ../..
compose up --build --detach

# a page that takes a connection and says nothing is waited on for as
# long as curl waits, so the limit is a time and not a count
last=$(($(date +%s) + 180))
until curl -sS --max-time 5 http://127.0.0.1:18101/ 2>/dev/null | grep -q 'Not connected' \
    && curl -sS --max-time 5 http://127.0.0.1:18102/ 2>/dev/null | grep -q 'Not connected'; do
    if [ "$(date +%s)" -ge "$last" ]; then
        echo "FAILED: the peers' own pages never answered on this machine"
        exit 1
    fi
    sleep 1
done

cargo test --locked -p geese-app -- --ignored --nocapture in_containers
