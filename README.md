<!-- markdownlint-disable MD033 -->
<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/lockup-dark.svg">
    <img src="brand/lockup-light.svg" alt="Geese" width="420">
  </picture>
</h1>

<p align="center">
  <strong>A self-hosted personal assistant where every tool call is a signed record, and every service's secret stays in one container.</strong>
</p>

<p align="center">
  Built on <a href="https://github.com/jacoblapenna/fastatp">FastATP</a>
</p>

<!-- markdownlint-enable MD033 -->

---

> **Work in progress.** Geese does not run an assistant yet. It is being
> built in the open, one pull request at a time, and
> [`FINDINGS.md`](FINDINGS.md) keeps an honest account of where the design
> is plainly better than an agent holding every key, and where it had to
> be worked around.

Geese is a personal executive assistant you host yourself, built on
[FastATP](https://github.com/jacoblapenna/fastatp).

- **The model never holds a credential.** A model can only propose. Each
  tool call is a signed record, and it is written where a service can
  read it only if your rules let it through.
- **Permissions are declarative, and they are signed records too.** Each
  service you connect has one record in a repo only your peer reads:
  which tools are allowed, which need your approval each time, which
  are never called. With no record, nothing is written to that service
  at all. A call that needs approval waits in your repo, and the service
  does not learn of it until you say yes.
- **Each service's token lives in one container** and crosses one wire,
  from that container to that service. (That last wire is out of our
  hands. If a service adopted a FastATP peer in place of MCP, no secret
  would need to cross at all. But alas, the incumbent is the popular
  choice today, so Geese puts a peer in front of each service's MCP wire.)
- **The repos are the audit trail**, and editing a capability stops a
  service.
- **The model is replaceable.** A model is one more service peer, so a
  local model and a hosted one swap without changing anything else.

## The cast

| Peer | What it does |
| --- | --- |
| You | Your own peer. It holds your keys, keeps each service's rules, holds every call that needs your approval until you give it, and runs the concierge: the loop that turns what you ask into requests to a model and calls to services. It holds no service's credentials and no model. |
| A service peer, one per service | Turns one MCP server into signed records, and is the only place that service's token lives. |
| A model | A service peer like any other: it answers inference requests with proposals. |

Nothing is public. Every pair of peers that talks does so over a tunnel,
and service peers never reach each other.

## Why there are containers at all

Each service peer is a container with a login page, a token and a firewall.
All of that is there because the service speaks MCP, which needs a client
that holds a secret and makes calls. Geese puts that client in a box and
lets nothing else touch it.

A service that ran a FastATP peer of its own would need none of it. It
would open a repo for your assistant, your assistant would follow it, and
it would follow yours. No container, no login page, no token to keep.
So a service peer's container is treated as that peer already: it shares
no folder with yours, it is connected on its own page the way you sign
up to a service, and it is told of your peer and of nothing else you
use.
Geese is built for that world and bridges to this one, and it says so in
the product wherever a piece exists only because of the bridge.

## What runs today

Geese is written in Rust on the
[`fastatp`](https://crates.io/crates/fastatp) crate, and it is one binary:
every peer in the cast is the same `geese` program with a different
configuration. Minting a peer is one command:

```bash
cargo run -p geese -- id --state ./state/me
```

That prints the peer's DID. The first run mints a key in the folder you
named, and every later run with that folder is the same peer. Nothing was
registered anywhere and nobody was asked: the peer's name is its public
key. A new folder is a new peer. The folder holds the peer's key: git ignores
any folder named `state`, so keep peers under one or outside the checkout.

Running a peer is one more, with a config file that says which peer it
is:

```bash
geese run --config /etc/geese/me.toml
```

```toml
name = "me"
role = "user"                 # user, model or service
state = "/state"              # this peer's keys and repos

[tunnel]
interface = "wg0"
port = 51820                              # WireGuard, UDP
endpoint = "me.example.com:51820"         # where the other peers send to;
                                          # the user's peer may leave it out
serve_port = 2583                         # repos, inside the tunnel only

[peers]                       # your own names for the peers you connect
model = "model"
services = ["time", "fetch"]

[pages]                       # where each one's own page is
model = "http://127.0.0.1:8101/"
time = "http://127.0.0.1:8102/"
fetch = "http://127.0.0.1:8103/"

[dashboard]
listen = "127.0.0.1:8080"     # the dashboard, on this machine only
archive = "/archive"          # the trail: proofs of what this peer signed or read
```

Nothing in the file has a default that names a place, and it holds no
peer's key and no secret two peers share: a peer mints its keys the first
time it starts. Only the user's peer
names other peers, and it shares no folder with any of them. It may name
none yet: with no `[peers]` it starts on an empty dashboard, and with
services and no model it reads and rules them and refuses every ask,
since nobody would work on one. A model
peer's file and a service peer's file name nobody: each has `[page]`,
the loopback address its own page listens on, and waits there.

The peers are connected the way you sign up to a service. Open the
user's peer at its `[dashboard]` address and it shows the model and each
service with a Connect button. Connect sends your browser to that peer's
own page with your peer's hello (its DID, its WireGuard public key,
where to send to, and the DID of the one repo kept for that peer),
which is all public. The page shows who is asking and waits for its
button. Pressed, it keeps your hello and sends you back with its own.
From then on the two read the one repo each keeps for the other. A
peer already connected under a name is held to its DID and tunnel key;
Disconnect on a peer's own page makes it forget yours. The dashboard
opens once the model and every service are connected, and what was
connected is kept, so a peer started again asks for nothing. Adding or
dropping a service on your side is an edit to this file and a restart.
Each role has tables of its own:
`[dashboard]` (a loopback address to listen on and a folder for the
archive) and, if wanted, `[concierge]` (the loop's limits) for the
user's peer, `[model]` (an endpoint and a model's name,
or `kind = "rote"` for the stand-in) for a model peer, and `[server]`
(the MCP server's command line, and an environment it is started with)
for a service peer. A value under `[server.environment]` is handed to
the server as written, so a key put there is a secret in the config
file, and that file is then one to keep private. `[login]` is the other
way to give a server a credential, and it keeps the key out of the
config: the names of the environment variables the server reads a
credential from. Each is typed on the service peer's own page and kept
in that peer's state folder. `geese run` brings
up the peer's WireGuard interface, so it needs `CAP_NET_ADMIN` and
nothing else; in a container, drop every other capability.

A whole install runs end to end this way, in containers: the user's
peer, a model peer and a service peer, each started from
its config file on a real WireGuard tunnel, sharing no volume. The test
does what a user does: connects the model and the service on each one's
own page, then, through the user's peer, asks with no rules signed and sees
nothing sent, signs rules, asks, approves the call that waits, reads
the answer, walks the call back to the words, then blocks the tool and
watches the next call go nowhere.

```bash
tests/install/run.sh
```

A second test is about the tunnel alone: three peers, where the reader a
host admits reads its repo, a peer nobody admitted gets no answer, and
an evicted reader is cut off.

```bash
tests/tunnel/run.sh
```

Both need Docker with Compose and a Linux kernel with WireGuard, and the
first needs `jq`. The containers and their networks are removed when a
test is done; the images it built stay in Docker.

What a user does, they do on a page the user's peer serves, to the
machine it runs on and to nothing else: ask, take an ask back, set each
tool of a service as allowed, requires approval or never and sign that,
stop a service by deleting its rules, say yes or no to a call that waits,
read the answer, and walk any call back to the words that asked for it.
The page holds no key. Each button is a request to a small JSON
interface on the same peer. An ask, a set of rules and an approval are
records that peer signs; taking an ask back and stopping a service
delete a record, and reading the state or a trail signs nothing. The peer checks that a request
is for its own address and from its own page, because loopback is every
page open in the browser, and the page is sent with a policy that lets
it load only its own files. It is built into the `geese` binary:
nothing is fetched from anywhere, and no Node runs. A service
peer whose config has a `[login]` table also asks, on its own page, for
what its server needs. That page is linked from the dashboard and is on
loopback only: what is typed
there is kept in that one peer's folder and handed to that one server,
and Geese writes it in no record. A server that sends its key back as a
tool's result has put it in that result; Geese keeps a result whole.
What is not built yet is logging in to a server
through OAuth, and `geese add` with the one command that starts it all;
until then each page, the dashboard and each peer's own, opens
only in a browser on the machine or in the container its peer runs
in, and connecting takes one browser that reaches both: peers on one
machine, or each step taken where its page is, as the install test
does. The
model peer speaks to any endpoint with the chat completions protocol, a
local model served by Ollama or llama.cpp included. A small MCP server
with harmless tools and no login (`standin-mcp`) is built beside `geese`
for tests and for trying things with nothing to sign up for.
[FINDINGS.md](FINDINGS.md) says what building each part showed: where
the peer design is plainly better, and every workaround.

To see whether a model you run proposes tool calls, before any peer is
put in front of it, ask it by hand. Put your own endpoint and model in
place of the two below (for a model served on the same machine, that
machine's own address and the port its server listens on). Nothing is
run, because a proposal is only a proposal:

```bash
cargo run -p geese --example try_model -- \
    https://example.com/v1 your-model "Use the echo tool to say honk."
```

### The user's peer as an app

`geese-app` is the user's peer as a native app, built on
[Rune](https://github.com/anomalyco/rune). Linux today. Starting the app
starts the peer: its keys, its repos and its tunnel are all in that one
process, and its WireGuard runs inside it, so it asks for no root and
leaves no network interface behind.

```bash
GEESE_CONFIG=/etc/geese/me.toml cargo run -p geese-app
```

It reads the same file `geese run` does for a user's peer, from
`GEESE_CONFIG` or from `me.toml` in the app's own config folder
(`~/.config/geese/` on Linux). It shows the model and each service with
a Connect button that opens that peer's own page in your browser. Once
they are connected it shows:

- **Asked**: what you asked for, each call that waits on you with
  Approve and Deny, and the answers. Under any call, "Where did this
  come from?" walks it back to the words you typed, record by record,
  with the peer that signed each one.
- **Services**: each tool a service offers, with Allow, Ask me and
  Block. Pressing one signs new rules for that service, and the service
  reads them: a blocked tool is refused by the service itself.
  A service that waits for something only you can give, a token typed
  or a login, says so here and opens its own page in your browser. What
  you type goes to that service's peer and never to the app.

- **Add a service**, on the Services tab and on the Connect screen:
  see below.

The dashboard is still served at the app's `[dashboard]` address as
before.

The first time the app is started with no config file of its own, it
writes one: a peer that names nobody, kept in the app's own data folder.
Its keys, and so its DID and its pen, are minted when it starts, and the
window opens empty, ready for a model and services to be added. A file
named in `GEESE_CONFIG` is yours to write and is never written for you.

The app's peer needs no port anyone can reach. Leave `endpoint` out of
its `[tunnel]` and it hands over a hello with no address: it sends first
to every peer it is connected to, and each answers where that came from.
A laptop behind a home router is a whole peer this way. Only the user's
peer may leave it out, because two peers that both wait never meet.

A test runs the app's peer on your machine against a model peer and a
service peer in containers, each on a Docker network of its own with its
page and its tunnel port published on your loopback only. It connects
both, lets a tool be asked about, asks, approves the call, reads the
answer, walks the call back, then blocks the tool and sees the next call
refused:

```bash
tests/app/run.sh
```

A peer's page listens on loopback, and a container's loopback is not
your machine's, so in each container one port is carried to the page
(`socat`, started by `docker/standin`). That is there because the peer
is in a container, and a peer on a machine of its own needs none of it.

### A service from a registry

`geese::registry` looks a server up in an MCP registry by name and
answers with what a service peer would run: the package from npm or
PyPI at the version the entry names, the settings the entry gives a
value for, and the names of what must be typed on the service peer's
own page. The registry's address is yours to give; there is no default.
The command is built by Geese and never taken from the entry, and a
name or version that is not plainly one is refused.

A server offered only at a URL, as a container image, or with an
argument it must be started with is refused, with what it is offered
as. A service peer speaks MCP to a program it starts, over stdio.

Three images run a peer in a container on your own machine. Build the
ones you need:

```bash
docker build --target standin        -t geese-standin .          # no runtime
docker build --target standin-node   -t geese-standin:node .     # npm packages
docker build --target standin-python -t geese-standin:python .   # PyPI packages
```

### Adding a service in the app

Type a server's name as your registry has it and press Look up. The app
shows what it found: the version, the one command that would be run,
the image its container would be made from, and the names of anything
you will have to type on its own page. Give it a name of your own and
press Start it.

The app then starts one container for it, on a Docker network of its
own, with its page and its tunnel port published on your loopback and
nowhere else, and with every capability dropped but the one a peer
needs to set up its tunnel. When its page answers, your peer names it
and it appears with a Connect button like any other. If Docker already
has a container, a volume or a network of that name, nothing is done.
If it cannot be started, or its page never answers, what was started is
taken away again, and anything that could not be is said.

What the app needs to be told is in `app.toml`, beside your peer's
config file:

```toml
registry = "https://registry.example.com"   # where servers are looked up
docker = "docker"                            # optional: what starts a container

[images]                                     # built from this repository, above
node = "geese-standin:node"
python = "geese-standin:python"
model = "geese-standin:model"                # for a model's peer; needed to add one
```

### Adding a model in the app

A model is added the way a service is, and for the same reason: it is
behind an API and has no peer of its own, so the app runs a model peer
for it in a container. Until one is added, the Asked tab is the form:
your name for it, where its chat completions API is, the model's name
there, and how many seconds one answer is waited for. Nothing has a
default.

The API is called from inside the container. If the model runs on this
machine, the container reaches it as `host.docker.internal`, not as
`127.0.0.1`, and the model has to listen where a container can reach
it. One model is used for now: a second is refused, not picked between.
A model whose API wants a key cannot be added in the app yet; the key
would be typed on the model peer's own page, as a service's is.

Each service or model added is one file, `services/<name>.toml`, beside it: the
config its container reads. Your own config file is never written to.
To remove a service, stop the app, then:

```bash
docker rm --force geese-<name>
docker volume rm geese-<name>
docker network rm geese-<name>
rm services/<name>.toml
```

Starting a container means running `docker` as you. On Linux, whoever
may do that may do anything on the machine, which is Docker's rule and
not Geese's; the app has no more of the machine than you gave your own
account. Removing a service from the app is not built yet.

## The name

The peers of a goose are geese.

## License

[MIT](LICENSE)
