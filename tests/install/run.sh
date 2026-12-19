#!/bin/sh
# A whole Geese install in containers, each peer run from a config file
# with `geese run`, on real WireGuard tunnels. It does what a user does:
# connect the model and the service on each one's own page, then,
# through the dashboard's interface on the user's peer, sign rules, ask,
# approve the call, read the answer, walk it back, then change the rules
# and watch the service stop.
#
#   tests/install/run.sh
#
# Needs Docker with Compose, jq, and a kernel with WireGuard (Linux 5.6
# or later; `sudo modprobe wireguard` if it is not loaded). The
# containers and their network are removed at the end.
# What stays on the machine is in Docker: the image built here
# (geese-install-test) and the base images it pulled.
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
    exit "$status"
}
trap finish EXIT

# the dashboard answers on the user's peer's own loopback and nowhere
# else, so it is asked from inside that container
page() {
    method=$1 path=$2
    shift 2
    compose exec -T me curl -sS --max-time 10 -X "$method" \
        -H 'content-type: application/json' "$@" "http://127.0.0.1:8080$path"
}
state() { page GET /api/state; }

# what a browser would be sent on to, by a request made in one container
moved() {
    container=$1
    shift
    compose exec -T "$container" curl -sS --max-time 10 -o /dev/null -w '%{redirect_url}' "$@"
}

# connect a peer as a user does: press Connect at the user's peer's
# front door, press the button on the peer's own page, and come back.
# Each page is on its own container's loopback, so each step is taken
# in the container that serves it.
connect() {
    name=$1
    there=$(moved me "http://127.0.0.1:8080/connect/$name")
    own=${there%%/connect\?*}
    sent=${there#*/connect\?}
    if ! compose exec -T "$name" curl -sS --max-time 10 "$there" | grep -q 'asks to connect'; then
        echo "FAILED: the page of $name did not ask before connecting (sent to: $there)"
        exit 1
    fi
    # sent here, and no button pressed: nothing is connected
    if compose exec -T "$name" test -e /state/connected/user.json >/dev/null 2>&1; then
        echo "FAILED: $name was connected without its button"
        exit 1
    fi
    back=$(moved "$name" -H "origin: $own" --data "$sent" "$own/connect")
    case $back in
    http://127.0.0.1:8080/connected\?*) ;;
    *)
        echo "FAILED: the page of $name sent the browser to: $back"
        exit 1
        ;;
    esac
    if [ "$(moved me "$back")" != http://127.0.0.1:8080/ ]; then
        echo "FAILED: the user's peer did not take the hello of $name"
        exit 1
    fi
}

# wait until the state, put through a jq filter, is something
until_state() {
    what=$1 filter=$2 seconds=$3
    while [ "$seconds" -gt 0 ]; do
        found=$(state 2>/dev/null | jq -c "$filter" 2>/dev/null || true)
        if [ -n "$found" ] && [ "$found" != null ] && [ "$found" != false ]; then
            echo "$found"
            return 0
        fi
        sleep 1
        seconds=$((seconds - 1))
    done
    echo "FAILED: never saw $what" >&2
    echo "the state at the end: $(state 2>&1 || true)" >&2
    return 1
}

# ask for an echo, and answer with the ask's address
ask() {
    page POST /api/asks -d '{"words": "Please echo {\"text\": \"honk\"} for me."}' \
        | jq -er '.ask.uri'
}

compose down --volumes --remove-orphans >/dev/null 2>&1 || true
compose up --build --detach

echo "1. three peers, started from three config files, share nothing until each is connected"
seconds=180
until compose exec -T me curl -sS --max-time 5 http://127.0.0.1:8080/connect 2>/dev/null | grep -q 'Not connected yet' \
    && compose exec -T model curl -sS --max-time 5 http://127.0.0.1:8101/ 2>/dev/null | grep -q 'Not connected' \
    && compose exec -T standin curl -sS --max-time 5 http://127.0.0.1:8102/ 2>/dev/null | grep -q 'Not connected'; do
    seconds=$((seconds - 1))
    if [ "$seconds" -le 0 ]; then
        echo "FAILED: the peers' own pages never answered"
        exit 1
    fi
    sleep 1
done
# no dashboard yet, and no peer's folder holds anything of another's
if [ "$(compose exec -T me curl -sS -o /dev/null -w '%{http_code}' http://127.0.0.1:8080/api/state)" != 503 ]; then
    echo "FAILED: the dashboard answered before anything was connected"
    exit 1
fi
connect model
connect standin
# a service knows of the user's peer and of nothing else
kept=$(compose exec -T standin ls /state/connected | tr '\n' ' ')
if [ "$kept" != "user.json " ]; then
    echo "FAILED: the service peer keeps: $kept"
    exit 1
fi
until_state "the service's tools" \
    '.services[0] | select(.name == "standin" and (.tools | length) == 6) | .did' 180 >/dev/null

echo "2. the dashboard answers on the user's own machine and nowhere else"
if compose exec -T model curl -sS --max-time 5 http://me:8080/api/state >/dev/null 2>&1; then
    echo "FAILED: the dashboard answered another machine"
    exit 1
fi

# the page itself comes from the same peer, built into the binary
if ! compose exec -T me curl -sS --max-time 10 http://127.0.0.1:8080/ | grep -q 'src="./app.js"'; then
    echo "FAILED: the user's peer did not serve the page"
    exit 1
fi

echo "3. nothing runs until the user signs rules, and then only with a signature"
unruled=$(ask)
reason=$(until_state "a call refused for want of rules" \
    ".asks[] | select(.ask.uri == \"$unruled\") | .calls[0] | select(.state == \"refused\") | .refusal.reason" 90)
if [ "$reason" != '"no-rules"' ]; then
    echo "FAILED: with no rules signed, the call was refused as $reason"
    exit 1
fi
page PUT /api/services/standin/rules \
    -d '{"tools": [{"name": "echo", "mode": "ask"}], "otherwise": "block"}' | jq -e '.rules.uri' >/dev/null
until_state "the rules to show" '.services[0].rules.createdAt' 60 >/dev/null
first=$(ask)
call=$(until_state "a call that waits on the user" \
    ".asks[] | select(.ask.uri == \"$first\") | .calls[0] | select(.needsYou) | .call" 90)
page POST /api/services/standin/approvals -d "{\"call\": $call, \"approved\": true}" \
    | jq -e 'has("error") | not' >/dev/null

echo "4. the answer comes back, and the call walks back to the words"
answer=$(until_state "the answer" \
    ".asks[] | select(.ask.uri == \"$first\" and .state == \"done\") | .answer" 90)
if [ "$answer" != '"The tool said: honk"' ]; then
    echo "FAILED: the answer was $answer"
    exit 1
fi
seconds=60
# the words typed, and each step in order, each signed by a peer
walked='.words == "Please echo {\"text\": \"honk\"} for me."
    and ([.steps[].step] | .[0:5] == ["ask", "request", "proposal", "tool", "call"])
    and .steps[0].says.text == .words
    and .steps[4].says.tool == "echo"
    and ([.steps[].signedBy | startswith("did:key:")] | all)'
until page POST /api/trace -d "{\"call\": $call}" | jq -e "$walked" >/dev/null; do
    seconds=$((seconds - 1))
    if [ "$seconds" -le 0 ]; then
        echo "FAILED: the call did not walk back: $(page POST /api/trace -d "{\"call\": $call}")"
        exit 1
    fi
    sleep 1
done

echo "5. the user blocks the tool, and the service stops running it"
page PUT /api/services/standin/rules \
    -d '{"tools": [{"name": "echo", "mode": "block"}], "otherwise": "block"}' | jq -e '.rules.uri' >/dev/null
until_state "the tool to show as blocked" \
    '.services[0] | .tools[] | select(.name == "echo" and .mode == "block")' 60 >/dev/null
second=$(ask)
refused=$(until_state "the call to be refused" \
    ".asks[] | select(.ask.uri == \"$second\") | .calls[0] | select(.state == \"refused\") | .refusal" 90)
reason=$(echo "$refused" | jq -r '.reason')
if [ "$reason" != blocked ]; then
    echo "FAILED: the call was refused, but as $reason and not because the user blocked it"
    exit 1
fi

echo "passed: the first call ran with a signature and answered $answer; the second was refused: $refused"
