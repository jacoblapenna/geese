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
cards = "/cards"              # shared by the peers of the install

[tunnel]
interface = "wg0"
port = 51820                              # WireGuard, UDP
endpoint = "me.example.com:51820"         # where the other peers send to
serve_port = 2583                         # repos, inside the tunnel only

[peers]                       # the other peers, by the names on their cards
model = "model"
services = ["time", "fetch"]

[dashboard]
listen = "127.0.0.1:8080"     # the dashboard, on this machine only
archive = "/archive"          # the trail: proofs of what this peer signed or read
```

Nothing in the file has a default that names a place, and it holds no
peer's key and no secret two peers share: a peer mints its keys the first
time it starts. The peers are
introduced by what is public. Each writes a card (its DID, its WireGuard
public key, where to send to, and the DID of each desk it keeps) to the
folder they share, and reads the cards of the peers its config names. The
first card read for a name that holds the desks its reader needs is
pinned, and a card that later says another key under that name is
refused. Each role has tables of its own:
`[dashboard]` (a loopback address to listen on and a folder for the
archive) and, if wanted, `[concierge]` (the loop's limits) for the
user's peer, `[model]` (an endpoint and a model's name,
or `kind = "rote"` for the stand-in) for a model peer, and `[server]`
(the MCP server's command line, and an environment it is started with)
for a service peer. A value under `[server.environment]` is handed to
the server as written, so a key put there is a secret in the config
file, and that file is then one to keep private. `[login]` is the other
way to give a server a credential, and it keeps the key out of the
config: a loopback address for the peer's own page, and the names of
the environment variables the server reads a credential from. What is
typed on that page is kept in the peer's state folder. A service peer
with no `[login]` table serves no page. `geese run` brings
up the peer's WireGuard interface, so it needs `CAP_NET_ADMIN` and
nothing else; in a container, drop every other capability.

A whole install runs end to end this way, in containers: the user's
peer, a model peer and a service peer, each started from
its config file on a real WireGuard tunnel. The test does what a user
does, through the user's peer: asks with no rules signed and sees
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
first needs `jq`. The containers, their networks and their volumes are
removed when a test is done; the images it built stay in Docker.

What a user does, they do on a page the user's peer serves, to the
machine it runs on and to nothing else: ask, take an ask back, set each
tool of a service to allowed, requires approval or never and sign that,
stop a service by deleting its rules, say yes or no to one call that
waits,
read the answer, and walk any call back to the words that asked for it.
The page holds no key. Each button is a request to a small JSON
interface on the same peer. An ask, a set of rules and an approval are
records that peer signs; taking an ask back and stopping a service
delete a record, and reading the state or a trail signs nothing. The peer checks that a request
is for its own address and from its own page, because loopback is every
page open in the browser, and the page is sent with a policy that lets
it load only its own files. It is built into the `geese` binary:
nothing is fetched from anywhere, and no Node runs. A service
peer whose config has a `[login]` table serves a page of its own,
linked from the dashboard and also on loopback only: what is typed
there is kept in that one peer's folder and handed to that one server,
and Geese writes it in no record. A server that sends its key back as a
tool's result has put it in that result; Geese keeps a result whole.
What is not built yet is logging in to a server
through OAuth, and `geese add` with the one command that starts it all;
until then each page, the dashboard and a service peer's own, opens
only in a browser on the machine or in the container its peer runs
in. The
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

## The name

The peers of a goose are geese.

## License

[MIT](LICENSE)
