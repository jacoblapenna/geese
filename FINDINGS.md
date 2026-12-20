# Findings

Geese exists to answer a question: is [FastATP](https://github.com/jacoblapenna/fastatp)
worth building on for people, and not only for machines talking to
machines? This file keeps the evidence, for and against, as it turns up.

It has two halves, and both are written plainly:

- **Where the peer design is plainly better** than an assistant that holds
  every key and calls every service, with no record of what it did.
- **Workarounds**: where Geese had to build around something.

## How to read a workaround

Each one says what is done and why, whose limit it is, what it costs, and
what it says about FastATP.

Whose limit it is matters most:

- A workaround **where Geese meets MCP, OAuth or Docker** is the cost of
  bridging to how services work today. It stays in one place, and the
  product says so where you meet it: this piece exists because the
  service is an MCP server and not a peer.
- A workaround **between Geese's own peers**, where everything is FastATP,
  counts against FastATP. These are the ones Geese is built to find.

Nothing here is fixed by changing FastATP to suit Geese. FastATP's
philosophy does not move to fit an application. If a finding shows a gap
that FastATP could close in keeping with its own tenets, the entry says
what the change would be.

Every entry carries a status: **built** means the code is in this
repository, and **designed** means the decision is made and the code is
not written yet. A designed entry is a prediction, and it is corrected
when the code says otherwise.

## Where the peer design is plainly better

### A peer has a name the moment it starts

**Built.** `geese id --state <folder>` mints a key and prints a DID. That
is the whole of becoming a peer: no account, no client registration, no
server to ask, no domain. The name is the public key, so anything the peer
signs can be checked by anyone who has the name, with no lookup.

Compare what an MCP client needs before its first call to a service that
wants a login: a registered client identity, a redirect address the
service accepts, and a token the service issues and can take back. Every
Geese peer skips all of it for every other Geese peer. Only the hop to an
MCP server still needs it (see workaround 1).

It also makes starting over cheap. Delete the state folder and the key is
destroyed with it; start again and a new peer exists, which no capability
names, so it can do nothing until the user grants it something.

Deleting the folder withdraws nothing by itself. A capability that named
the old peer stays in the user's repo until the user deletes it, and
anyone who kept a copy of the old key could still act under it. So a
peer that is lost or may have been copied is cut off the way any peer is:
the user deletes the capabilities that name it. Absence is revocation,
and it is the user's repo that says so, never the peer's own folder.

### Every step names the exact record before it

**Built**, as the record shapes and the check (`geese::custody::trace`).
The peers that write these records come next.

A tool call is a record in the repo the user's peer keeps for that
service. It names the model's
proposal it came from, the proposal names the request it answers, and the
request names what the user typed. Each name is an address and a hash, so
a step that changes breaks every later step that names it. The check walks
from any call back to the user's words, through every earlier round of
the conversation, and refuses the chain at the first step that does not
hold: arguments the model did not propose, a tool described to the model
as something it is not, an answer no service gave, words the user did not
sign.

An agent that calls MCP servers directly has a log, if it kept one, and
the log is the agent's own account of itself. Here each step sits in the
repo of the peer that took it, under that peer's key, so no one peer can
rewrite another's step, and none can rewrite its own without breaking the
steps built on it.

What the walk does not prove, said plainly:

- **Who should have signed.** It reports whose repo each step is in. It
  does not decide that the proposal came from a model the user chose, or
  the answer from the service that owns the tool. The reader holds those
  against what the user granted. That check arrives with the capability
  records.
- **What is missing.** A peer can delete a record from its own repo, and
  a walk that starts from a call cannot see a call that was removed.
  Workaround 4 is the answer to that: the user's peer keeps what it saw.

### The answer starts at no, and a yes is a signed record

**Built** (`geese::rules`, `geese::gate`).

What a service may be asked to do is a record the user signs, one for
each service, in a repo nobody but the user's peer reads: which tools
are allowed, which need a yes each time, which are never called, and
what holds for a tool the record does not name. With no such record
nothing is written to that service. Allowing every tool is possible,
and is the user's to say in so many words; it is never what an absent
or unreadable record means.

A yes is a record too, signed by the user's key, naming one call by
address and hash. It cannot be replayed for another call, or stretched
to cover that call with other arguments, because then the hash is
another.

Compare the usual agent: approval is a click in the agent's own
window, and the model that wanted the call is in the same process as
the thing that enforces the click. Here the model is another peer with
no pen in the user's repos. All it can do is write a proposal. What an
MCP server says about its own tools ("read-only") plays no part.

Stopping a service is deleting a record: from then on nothing more is
written for it. A call already written has been asked for, and the
service may still run it. No token has to be revoked anywhere for the
assistant to lose its reach.

### A reader of one desk cannot read the next

**Built** (`geese::host`, `geese::tunnel`; tested through FastATP's own
doorman and on a real WireGuard tunnel).

Each peer keeps a separate repo for each audience. A service peer reads
the desks the user's peer keeps for it and no other, and when it asks for
another desk it gets the answer a stranger gets: the repo is not even
admitted to exist. Who is asking is settled by the WireGuard tunnel the
request arrives through, and never by anything the request says about
itself. There is no token to steal and replay.

Who may read a desk is a signed record in that desk. Cutting a reader
off is deleting the record: that desk closes to it, its tunnel closes
with the last desk that admitted it, and a signed revocation stays
behind saying when and why. After a crash the peer rebuilds its tunnels
from the records alone.

This is tested three ways: against an in-memory interface, over real
sockets on loopback (where a desk refuses even a reader it admits,
because loopback is no tunnel), and in containers on a real WireGuard
tunnel (`tests/tunnel/run.sh`, run in CI). There the kernel is what ties
a request to a key. The admitted reader reads the desk. A third peer on
the same network, with a tunnel of its own that nobody admitted, gets no
answer at all. The host listens on nothing outside the tunnel. And a
reader evicted from the one desk it read is cut off at the note it had,
with the host's interface left holding no peer. That last result has a
condition: a reader that another desk on the same host still admits, or
that the host itself reaches out to, keeps its tunnel, and a stream it
had open with it (workaround 10).

With MCP, the usual shape is one agent process holding every service's
token, each good until someone remembers to revoke it at that service.

### A copy that mends itself and never goes backwards

**Built** (`geese::watch`, tested through FastATP's own doorman, and over
real sockets on loopback).

Each peer keeps a verified copy of every repo it reads and decides from
the copy. Nothing is held that the repo's own key did not sign, and a
repo offered under another peer's name is refused whole.

The copy is the whole repo as it stands, so a record its owner deleted
is gone from it. That is what makes "absence is revocation" true in
practice: an approval that was withdrawn approves nothing, without
anyone sending a message to say so.

When a frame is lost, spoiled or refused, or the stream ends, the copy
fetches the owner's whole repo again, verifies it and carries on. Until
it can, it keeps what it last verified and says in plain words what is
wrong. A peer that was never admitted finds out it has been by trying
again; nothing is restarted.

A quiet repo and a dead link look the same to whoever is listening, so
when nothing at all has come for a while the copy asks again. A producer
that is gone, or that refuses the reader and sends it nothing, is
reported within that while plus the time allowed for an answer, and not
at the next record, which may never come. Silence is the trigger: a
stream that keeps delivering is never doubted (workaround 10).

It also keeps its place in a small file. A signed state stays validly
signed for ever, so a copy started again with nothing to compare against
would take an old repo, deleted approvals and all, if that is what it
was shown first. With its place kept it refuses anything older, and a
test shows both halves: refused with the file, taken without it.

Almost none of this is Geese's own code. FastATP's `RepoMirror` does the
verifying, the ordering and the refusing; Geese supplies the loop around
it (about 150 lines).

### A service is told only what the user let through

**Built** (`geese::gate`, `geese::service`; tested with a real MCP
server process behind the service peer).

Each service reads one repo the user's peer keeps for it, and acts on
what lands there. One piece of code writes in those repos, the gate;
the rest of the program only reads them. Before every
write it reads the user's rules for that service as they stand at that
moment.

So a call that needs approval is not sent and then held back by the
service. It is a record in the user's own repo, and the service does
not know it was ever proposed. On a yes the gate reads the rules again
and writes the same record, under the same key, where the service
reads. On a no, or with the rules deleted in the meantime, it writes a
refusal beside the call and the repo the service reads does not change
by one commit. A test checks exactly that: the rev of that repo before
and after.

This is where a peer design beats an agent holding a token for every
MCP server. There, "the agent did not call the tool" is the agent's
word. Here it is the absence of a signed record in a repo with a
history, and the proposal, the refusal and the user's answer are
signed records beside it.

It is also the design that survives a service running a peer of its
own. Such a service would follow the one repo kept for it and do
whatever its developers chose with what it read there; nobody could
ask it to enforce the user's rules. The rules have to hold on the
user's side of the wire, and now they do. The container Geese puts in
front of an MCP server is dumb for the same reason: it lists tools and
runs what lands.

**What was given up.** Until this change the service peer read the
rules and the approval itself and refused what they did not cover, so
a fault in the user's peer could not make a service run something
unapproved. Now one program, the user's peer, both proposes to write a
call and decides whether it may. What still stands between a model and
a service: the model is another peer and can only propose, the gate is
one small module that every write goes through, and each decision is a
record. The rules that went stale when the user stopped showing up
went with the old design too: they measured how long a remote peer
might act alone, and nothing remote decides now.

### A call has one answer, because of where the answer is kept

**Built** (`Ref::key`, `geese::service`).

A result is kept in the service peer's repo under a key made from the
call it answers: a hash of the call's address and of the call's own
bytes. The user's answer to a call that waits is kept the same way,
under a key made from that call, in the user's main repo. So "has this
call been answered" and "did the user say yes to this call" are each
one lookup. The service peer looks under
that key before it does anything with a call, and a call with a result
or a refusal there is left alone.

That is what makes a service peer safe to restart. It keeps no list of
what it has done. Started again, it reads the calls, and each one
either has a record under its key or it does not. A call is never run
twice because a queue was replayed or an acknowledgement was lost.
Nothing was built for this; it follows from records having addresses
and hashes.

The one place it cannot reach is inside the MCP server, and workaround
16 is about that.

### A frozen repo keeps a copy on a disk that cannot change it

**Built** (`Watch::start_frozen`). No peer in the cast uses it since
the rules stopped leaving the user's peer.

A watch can keep what it follows on disk as a frozen repo: FastATP's
own notion of a repo this host has no pen for. It takes only states
that verify under the owner's key and are newer than the one held. A
service peer used it to keep the user's rules across a restart, when
the service peer was what decided. Keeping that copy took about forty
lines. Keeping it current is workaround 15.

### A model that was talked into something can only write a record

**Built** (`geese::inference`, tried by hand against a local model).

A model peer has no tools, no tokens for any service and no way to
reach one. It reads requests from one repo and writes proposals to its
own. Whatever a web page or an email in a tool result persuades it of,
the most it can do is propose a call, and a proposal runs nothing: the
concierge turns it into a call only if it names a tool that was on
offer, and the gate writes that call for the service only under the
user's rules.

What the model is shown is not a transcript a client assembled and
sent. The model peer builds it from records: each request after the
first names the proposal it follows, and the peer accepts only
proposals it wrote itself and still holds unchanged. A request that claims the model said
something it did not is answered with an error. So "what did the model
see before it proposed this" has an exact answer, in records, for
every call.

And the model is one implementation of a two-function trait. Swapping
a local model for a hosted one is a different peer in the same seat;
the hosted model's API key lives in that peer and nowhere else.

### The concierge remembers nothing, and loses nothing

**Built** (`geese::concierge`, an ask to an answer end to end in tests
with three real peers, the stand-in model and the stand-in MCP server).

The concierge is the one part of an agent that usually holds
everything: the conversation, the tool list, every service's token,
the loop. Here it is a loop inside the user's peer that writes records
and nothing else. It has no credential for any service, it does no
thinking, and it keeps no state of its own. Where a piece of work stands is read from the repos each time:
its own requests and calls, the model's proposals, the services'
results and refusals. Stop it with a call waiting on the user, sign
the approval while it is down, start it again, and the work carries on
with one request and one call fewer to write, not one more. Nothing
was designed for that. It is what is left when the loop's only memory
is signed records other peers already hold copies of.

It cannot decide a call is sent. It hands each call to the gate, which
decides from the user's rules. It checks every call a proposal
asks for before it writes any, so a proposal that names one tool the
model was not shown makes no call at all. And when the user deletes an
ask, or the work is stopped for any other reason, the concierge
deletes the calls of that ask nobody has answered, the ones that wait
for the user included. A yes that comes after approves a record that
is no longer there, and nothing is written for it.

For each ask it writes one record in a repo the dashboard reads: working
and on what, done with the address of the proposal that is the answer,
or stopped and why. A dashboard needs nothing else to show progress,
and nothing in it is the concierge's word alone: the answer it points
to is the model peer's signed record.

### The trail is on the user's disk, and nobody has to be believed

**Built** (`geese::archive`, `geese::user`; a call traced with every
other peer stopped, and after the concierge deleted it).

The user's peer follows every other peer and files a proof of each
record before its own copy shows it, and a proof of each of its own
records as it signs them. A proof is the record, its path through the
repo's tree and the commit the owner signed. A peer's name is its key,
so checking a proof needs nothing but the file.

So the question "why did this call happen" is answered from one folder.
Every other peer can be switched off. The concierge can have deleted
the call and the user can have taken the ask back: both are still
there, under the hash they had. What each step says does not rest on
the user's peer being honest either. Hand the folder to someone else
and they can check each step against the key of the peer that signed
it: the user's peer cannot forge a step or change one. What it can do
is leave one out, so the folder shows what happened and not that
nothing else did. Reading the archive checks every file again, and a
file that was swapped for another sound proof is refused by name.

A record of the user's own is signed and filed together or not at
all. If the archive will not take the proof, the repo is put back as
it was and the user is told. For the moment between, the record was
live.

An agent that calls MCP servers keeps a log. A log is the logger's
account of what happened. This is each party's own signature on its
own part.

### An install is config files with no secret in them

**Built** (`geese::config`, `geese::connect`, `geese::peer`; three
peers booted from three files on real tunnels by
`tests/install/run.sh`).

Each peer starts from a short file: its name, its role, a state folder
and its tunnel's ports. There is no key of any peer in it and no secret
two peers share. A peer's signing key and its tunnel key are minted by
that peer the first time it starts, and stay in its folder.

Two things a peer needs from outside are still secrets, and each stays
with the one peer that uses it. A hosted model's key is kept in a file
the model peer's config names. A credential an MCP server takes from
its environment can be written in that service peer's own config, under
`[server.environment]`, and goes to that one server (see workaround 1
for logging in).

Only the user's peer names anybody: a model and some services, by
names of the user's own choosing, and where each one's own page is. A
model peer's file and a service peer's file name nobody at all. Neither
knows a user's peer exists until it is connected, and neither is ever
told of any other peer.

Compare an agent with a list of MCP servers. Its config file is where
the tokens are, or where the paths to them are, and the one process
that reads it holds them all. Here every config file could be published
but a service peer's that was given a credential, which holds that one
service's and no other.

### A service is connected the way you sign up to one, and learns of nobody else

**Built** (`geese::connect`, `geese::page`, `geese::door`; driven
through real pages by `tests/peer.rs` and, across containers that share
no volume, by `tests/install/run.sh`).

A service peer's container stands in for the day that service runs a
peer of its own somewhere else. Such a peer shares no disk with the
user, so nothing about it can be read from a folder. It is met the way
a service on the internet is met: on its own page.

The user presses Connect in their own Geese. The browser is sent to the
service peer's page carrying the user's peer's **hello**: its DID, its
tunnel's public key, where to send to, and the DID of the one repo kept
for that service. The page shows who is asking and waits for a button.
Pressed, the service peer keeps that hello and sends the browser back
with its own, and the user's peer keeps that. Then each reads the one
repo the other keeps for it. The model is connected the same way.

Three things fall out of it:

- **Nothing in a hello is a secret.** No token is minted, exchanged or
  stored to connect two peers. An OAuth redirect looks the same from
  the chair and ends with a bearer token on somebody's disk. This ends
  with two public keys, each already its owner's.
- **A service knows of one peer.** It keeps one hello, the user's
  peer's, under the name `user`. No record, no file and no page tells
  it what else the user has connected, and the repo it reads holds the
  calls written for it and nothing else. The install test reads the
  service peer's folder after connecting and finds that one file.
- **Either side can end it alone.** Disconnect on the service's page
  makes it forget the user's peer and evict its reader. The user
  deleting a service's rules stops every call not yet written for it,
  whether or not the service agrees. A call already written may still
  run (see "A service is told only what the user let through").

The hello coming back is taken only with a value the user's peer made
for that one connection, once, within fifteen minutes. The page a peer
serves sends a browser back only to a loopback address, so it cannot be
made to send one somewhere of a stranger's choosing. A peer already
connected under a name is held to its DID and its tunnel key: the same
peer may move, and another is refused until the first is forgotten on
purpose.

What a connection lets a peer do is read one repo. What a service may
be asked to do is a different thing, said in a signed record in the
user's main repo. Connecting grants nothing.

### A peer needs no privilege, because its tunnel is a signature check

**Built** (`geese::userspace`), and what the user's peer stands on when
it is the app (`geese-app`).

FastATP asks one thing of a tunnel: that a connection can be traced to
the key that made it. Nothing in that needs the kernel. `Userspace` is
WireGuard and a TCP/IP stack inside the peer's own process, with only a
UDP socket asked of the machine, and it is the same `WireGuardInterface`
to FastATP as the kernel's. The serving side needed no change at all: a
caller is whoever the carrier says the connection came from, and here
the carrier is the stack, reading the address off a packet WireGuard
has already checked against the sender's key.

So a peer can be an app someone starts with a double-click. No root, no
`CAP_NET_ADMIN`, no interface left behind on the machine, and the same
code is the only way there is on a phone. An agent that holds every
MCP server's token has nothing like this to offer: its trust is in the
process, so there is nothing a tunnel would prove.

A test stands two such peers on loopback UDP: one admits the other to a
desk, the other reads it through FastATP's own source, a peer admitted
with an address that is not its own is not heard, and eviction ends the
reading. Another runs the app's own peer and a model peer in one test
process, each on its own tunnel: they are connected, an ask is made and
an answer comes back, with nothing privileged and nothing installed.
A third (`tests/app/run.sh`) runs the app's peer on the machine against
a model peer and a service peer in containers on the kernel's WireGuard:
the two kinds of tunnel are one tunnel to each other.

### The user's peer needs no address, and nothing is opened to the internet

**Built** (`[tunnel] endpoint` left out of the user's config, a hello
with no endpoint, `tests/app/run.sh`).

The user's peer is on a laptop or a phone, behind a router it does not
run. An agent that is called by its services, by webhook or callback,
needs a public address for that, and with it a certificate, a port
opened, and something to say who may knock. A Geese peer serves its
repos too, and still needs none of it: it hands over a hello with no
address, sends first to each peer it is connected to, and each answers
where that came from. The service then reads the user's repo over the
same tunnel, inward through the router, because the tunnel is two keys
and not two addresses. WireGuard does the roaming, and FastATP asked
for nothing more than WireGuard.

What makes it safe is the same thing that makes it work: who a caller is
was never its address. A peer is heard by its key or not at all.

Only the user's peer may give no address. Two peers that both wait never
meet, and a peer a service runs is one that can be found.

## Workarounds

### 1. Logging in to a service

**Built** for a key or a token that is typed (`geese::page`).
**Designed** for OAuth.

- **What.** Each service peer whose MCP server wants a credential
  serves a small page of its own, bound to the machine's loopback
  address, and the dashboard links to it. What the server needs is
  typed there. It is written to a file in that peer's state folder,
  for its owner alone, and handed to the MCP server in its environment.
  Geese writes it in no record: a test types a key, runs a call through the
  server that was given it, and then reads every other file of the
  install (every repo, the user's archive, every hello kept) and
  finds the key in none. That is a promise about Geese and not about
  the server: a tool's result is kept whole, so a server that sends its
  key back in one has put it in a record. When a server will not start,
  its own words about why stay in the service peer's log and are not
  copied into its status, since they may hold what it was given. The
  page never shows the key again, only that one is kept. Until every credential is typed the service peer stands by:
  it offers no tools and its status says what it waits for and where
  to give it. A key replaced or forgotten stops the server, and one
  the server will not start with is said in the same place.
- **Not built: OAuth.** The redirect is meant to come back to the same
  page, and the token to be kept in the same folder. It needs Geese to
  speak MCP over HTTP, which it does not yet (it starts a server and
  speaks over its standard input and output, workaround 14). A server
  that logs in through a browser cannot be used until then.
- **Whose limit.** OAuth's and MCP's. FastATP has no part in it: a login
  happens outside any record.
- **Cost.** One more small web server per service that needs a
  credential, each a way in to that peer's secret if it is exposed. It
  takes a form only from itself and only under its own address, has no
  script, and listens on loopback or not at all. The link the dashboard
  shows is that loopback address, and the dashboard shows it only when
  it is one. So it opens in a browser on the machine, or in the
  container, the service peer runs in, and from anywhere else it needs
  a forwarded port. With every peer in a container of its own that is
  a step the one command that starts an install has yet to take away. Changing a credential restarts the
  server, and a call that was with it at that moment is answered as a
  call that may have run (workaround 16). While a service stands by,
  an ask that needed it waits.
- **What it says.** FastATP does nothing to make this better, and the
  first thing a new user does with a service that wants a key is the
  part it cannot improve. A service that was itself a peer would need
  no login, no page and no container.

An earlier design encrypted a pasted key in the dashboard to the service
peer's public key and carried it there. It was dropped: FastATP has no
way to hand a peer a secret, and should not grow one. Anything that moves
a shared secret is built beside FastATP, never with it. Here the answer
was not to move the secret at all.

### 2. A client identity that needs a public web address

**Designed.**

- **What.** MCP's 2026-07-28 authorization rules identify a client by an
  HTTPS address that serves a small document about it. A self-hosted
  Geese has no public address, so an install names a document the Geese
  project hosts, or one the operator hosts.
- **Whose limit.** MCP's.
- **Cost.** A hostname an install depends on at login. It is the
  operator's setting, never a built-in default, and it sees no user
  data, but it is one place that can break every login.
- **What it says.** The incumbent assumes a client is a company with a
  website. A person running their own peer is the case it did not plan
  for.

### 3. JSON carried as text

**Built** (`geese::records`).

- **What.** A tool's definition, a call's arguments and a service's
  answer are kept in records as JSON text, not as record fields.
- **Whose limit.** atproto's data model, which FastATP keeps: a record
  holds no fractional numbers, and tool arguments do (`0.7`).
- **Cost.** What is inside is opaque to anything that reads records
  generally, the record's own schema cannot check it, and every reader
  parses twice.
- **What it says.** A real misfit for bridging MCP, where everything is
  free-form JSON. It would not arise for a service designed as a peer,
  which would choose whole-number fields.

### 4. The audit trail is kept beside the repos, not in them

**Built** (`geese::archive`, `geese::user`).

- **What.** The user's peer keeps a proof of every record it reads, in
  a folder of its own: one file a record, filed under the record's
  address and hash.
- **Whose limit.** atproto's, kept by FastATP: a repo is its present
  state. A record that is overwritten or deleted is gone from it.
- **Cost.** A second store, and a trail only as complete as what the
  user's peer read. A record written and deleted while it was not
  following was never seen.
- **A second cost, inside FastATP.** A proof is cut by a `Repo`
  (`Repo::prove`), which needs no signing key, only the blocks. A
  follower holds a `RepoMirror`, which has verified everything a proof
  needs and cannot cut one. So the archive stands in
  front of the mirror, decodes each frame itself, keeps a commit's own
  blocks as the proof of what that commit wrote, builds a throwaway
  copy of a fetched repo only to ask it for proofs, and then verifies
  each proof again because none of that went through the mirror. A
  commit that writes many records is kept whole once for each of them,
  because cutting one record's path out of it takes tree code FastATP
  does not export. It works and the files are small for the commits
  Geese's peers make, which write one record each, but the follower
  checks everything twice and reaches around the type that had the
  answer. Written up as FastATP todo 0180.
- **What it says.** The pitch is chain of custody, and a repo alone does
  not keep one over time. FastATP gives the proof, and the application
  does the keeping. Having built it, the split looks right: what to
  keep and for how long is the user's choice, and a proof is all the
  keeper needs. What is missing is a way for a follower to be handed
  the proof of what it just verified.

### 5. A repo for every audience

**Built** for standing repos (`geese::host`). Repos opened for one
request and closed after it are still to come.

- **What.** Reading is granted per repo, never per record. So each set of
  readers has its own repo, which Geese calls a desk: the asks
  and the report the user's peer keeps for itself, one for each model's
  requests, and one where the gate writes each service's calls. A desk has its own key, minted when it is opened, and its
  readers are capability records inside it.
- **Whose limit.** FastATP's, and by its own account: different
  listeners means different repos.
- **Cost.** Many repos, each with a key, readers and a follower. And two
  things FastATP left to the application:
  - *Its reconciler knows one repo, and the WireGuard interface is
    shared.* Revoking a reader in one repo takes its key off the
    interface even while another repo on the same peer still admits it,
    and reconciling one repo removes every other repo's readers. Geese
    tells each change which keys the other desks admit, and reconciles
    all desks together with code of its own. FastATP does this already
    for its short-lived private channels, but inside `PeerApp`, where an
    application cannot reach it.
  - *A server's first repo is public to whoever reaches the server.*
    With one repo that is right. With many, a peer admitted to any desk
    can read the first repo. Geese keeps nothing private there.
  - *A peer ends up with more than one name.* What a service peer
    writes is private to the user, so it goes in a
    desk, and a desk has its own key. The user's rules therefore name
    the service by its desk's DID, and the DID the peer itself goes by
    is only what it is admitted to other desks under. Rules name
    repos, which is exact, but the operator sees two DIDs for one
    service and `geese add` will have to keep them straight.
- **What it says.** Mixed, and worth being exact about. The mechanism is
  good: a reader of one desk asking for the next gets the same answer a
  stranger gets, the reason anyone can read is a signed record sitting
  in the repo itself, and ending it leaves a signed revocation behind.
  An agent with every MCP token in one process has nothing like this.
  But the building blocks assume one repo per peer or throwaway repos,
  and a long-lived repo per audience, the shape FastATP's own rule leads
  to, took careful code to hold together. Both gaps can be closed
  without touching the philosophy (a reconciler across the repos a
  server hosts, and a first repo that may be gated), and are to be
  raised with FastATP; no public issue is open yet.

### 6. Copies handed to the model

**Built** as record shapes (`OfferedTool`, `CarriedResult`), and the
check holds every copy to its original.

- **What.** A request to a model carries copies of the tool definitions
  and results it needs, with references to the originals.
- **Whose limit.** Geese's own choice: a model peer and a service peer
  never reach each other, so the model cannot read the originals.
- **Cost.** The same bytes stored again each round. And a copy of one
  more thing than was planned: a result is carried with the model's own
  id for the call it answers, because the call record that says so is
  in a repo the model peer cannot read. The user's peer, which reads
  both, checks the carried id against the call.
- **What it says.** Neutral. It is the price of sealing peers from each
  other, and the references keep every copy checkable.

### 7. The app starts a service's container, as the user

**Built** (`crates/app/src/add.rs`), replacing a `geese add` command
that was designed and never written.

- **What.** "Add a service" in the app writes the service peer's config
  file and runs `docker` twice: a network of its own, then one
  container on it with the page and the tunnel port published on
  loopback only and every capability dropped but `NET_ADMIN`. It waits
  for the page to answer, and takes everything away again if it does
  not. The user's own config file is not written; the added services
  are read from a folder beside it.
- **Whose limit.** MCP's and Docker's. A service that was a peer would
  be running somewhere of its own, and adding it would be connecting to
  it. An MCP server is a program that somebody has to run.
- **Cost.** Whoever may run `docker` on Linux may do anything on the
  machine, so the app asks for that much of the user. It holds no
  socket and no privilege of its own: it runs the program the user
  could run. A web page could not have done this, which is why the
  design first put it in a terminal; an app that is the user's own
  process can.
- **A model is the same case.** A model behind an API has no peer
  either, so "Add a model" runs a model peer in a container the same
  way, with one more thing given to it: Docker's name for this machine,
  since a self-hosted model's API is usually on it. A user's peer now
  starts with no model at all, reads and rules its services, and
  refuses every ask until one is added. A model whose maker ran a peer
  would be connected by the handshake alone, and one with its weights
  beside a real peer would be a process and not a container.
- **What it says.** Nothing about FastATP. It does say what the stand-in
  is for: the day a service runs a peer of its own, this whole entry is
  deleted and nothing else changes.

### 8. Rules a lexicon cannot say

**Built** (`Record::check` in `geese::records`).

- **What.** Each record type has a lexicon, which FastATP checks, and
  beside it a few rules written in code: a field that carries JSON is a
  JSON object of the right shape, a ref names the right type of record, a
  result's `isError` is the one its answer carries, a proposal finishes
  with `calls` when and only when it proposes some, one name is one tool
  in a request.
- **Whose limit.** The Lexicon language's, which FastATP keeps. A lexicon
  describes one field at a time. It cannot say two fields agree, or that
  a list has no repeats, and its `knownValues` is a hint that any other
  string still passes.
- **Cost.** The published lexicon is not the whole contract. Someone
  writing another peer that speaks these records has to read Geese's code
  or its docs to learn the rest, and a record can be valid by its lexicon
  and still refused.
- **What it says.** FastATP's derive made the lexicon half free: the
  struct is the schema, both ways, with no second definition to drift.
  The rules half is the application's to write wherever it sits, and
  Geese runs both on every read and every write through one trait, so no
  peer acts on a record that passed only the first. Nothing to change in
  FastATP: a schema language that could say all of this would no longer
  be atproto's.

### 9. A list of DIDs wrapped in objects

**Found** while the rules named the repos whose calls a service might
honour (`Caller` in `geese::rules`). That list went when the rules
stopped leaving the user's peer, and the limit is still FastATP's.

- **What.** The rules name the repos whose calls a service may honour.
  That is a list of DIDs, and it is written as a list of one-field
  objects (`[{"repo": "did:key:..."}]`), each holding one DID.
- **Whose limit.** FastATP's Rust derive. A lexicon can say what the
  items of an array are, but the derive cannot: a format on a
  `Vec<String>` does not compile. FastATP's own syntax checks are not
  public in the `fastatp` crate either, so the application cannot run
  the DID check itself without copying it.
- **Cost.** A wire shape with a wrapper nobody asked for, fixed from the
  first record written.
- **What it says.** A small gap, and squarely in FastATP: Python's
  `list[Did]` says this in one line. The fix is on-philosophy (the
  derive covering more of the Lexicon language it already implements)
  and is to be raised with FastATP; no public issue is open for it yet.
  Until it lands the wrapper is the honest form, because a list the
  lexicon cannot check is worse.

### 10. A stream open at eviction runs on while the tunnel stands

**Not worked around.** Pinned by a test
(`known_gap_a_stream_open_at_eviction_runs_on_while_the_tunnel_stands`)
that fails the day FastATP closes it.

- **What.** FastATP's doorman checks a reader when it opens a stream or
  fetches a repo, and not again. Evicting a reader deletes its
  capability and refuses everything it asks from then on, but a stream
  it already had open keeps delivering. What ends that stream is the
  reader's WireGuard tunnel being taken down.
- **Whose limit.** FastATP's. Its building blocks assume one gated repo
  on an interface, as in workaround 5, and there evicting a reader
  always takes its tunnel away. Geese puts every desk of a peer on one
  shared interface, so a reader's key comes off only when the last desk
  that admits it lets it go.
- **Cost.** With a desk per audience, a peer admitted to two desks on
  one host and evicted from one keeps its tunnel, for the other. So
  does a peer the host itself reaches out to, to read that peer's
  repos: the key stays on the interface for the host's own reading. If it
  had a stream open on the first desk, it goes on receiving that desk's
  new records until the stream breaks for some other reason. A reader
  evicted from its only desk on a host loses the tunnel and the stream
  with it. In the cast Geese ships, a service reads one desk on the
  user's peer, so removing a service always cuts it off. The case that
  leaks is a peer admitted to two desks on one host and taken off one.
  No peer in the cast is in that place.
- **What Geese does.** Nothing clever. The way to cut the stream from
  the application is to stop hosting the desk and host it again, which
  drops every reader and leaves two live handles on one repo. That is a
  kludge on a security boundary, and it would hide the gap. The limit is
  stated here and in the documentation for `Host::evict`.
- **What it says.** A real gap, and FastATP's to close: the server that
  holds the stream is the one that knows the capability is gone.
  Dropping a subscriber when its capability is deleted is in keeping
  with "absence is revocation", and needs no change to the philosophy.
  To be raised with FastATP; no public issue is open yet.

### 11. The follower FastATP ships cannot see a deletion

**Built** (`geese::watch`).

- **What.** FastATP's `PeerApp` follows a repo and hands each new or
  changed record to a handler. It does not report deletions, and it
  gives the application no way to ask what the repo holds now. Geese
  decides from what is present (rules in force, approvals not
  withdrawn), so it does not use `PeerApp` to follow. It runs FastATP's
  lower-level `RepoMirror` in a loop of its own.
- **Whose limit.** FastATP's, in its high-level interface only. The
  layer below has everything needed.
- **Cost.** About 150 lines that re-make what `PeerApp` already does
  inside: reconnect, recover from a gap, save the place. And Geese does
  without the rest of `PeerApp` (handlers, calls, private channels),
  because using it for some repos and a second follower for others would
  mean two of everything.
- **What it says.** FastATP's own tenet is that absence is revocation,
  and its friendliest interface cannot observe an absence. An
  application built on handlers alone would keep honouring a record
  after its owner deleted it. Two small additions would close it without
  changing the philosophy: a handler for deletions, and read access to
  the verified copy a follow already keeps. To be raised with FastATP;
  no public issue is open yet.

### 12. A dead link looks like a quiet repo

**Built** (`Pace::check` in `geese::watch`).

- **What.** FastATP's `WebSocketSource` reconnects by itself when a
  connection drops, for as long as it takes, and says so only in a log
  line. A reader whose producer is gone, or which was evicted and can no
  longer connect, waits inside the source and looks, from outside,
  exactly like a reader of a repo nobody is writing to. Opening the
  connection has no time limit either. Geese's watch promises to say
  what is wrong, so it does not rely on the source for that: when
  nothing at all has arrived for a set time (`Pace::check`) it closes
  the stream, fetches the producer's whole repo again and reopens,
  waiting no longer than a second set time for each answer
  (`Pace::patience`). An unreachable or refusing producer that sends
  nothing then shows up as trouble within the two together. It is
  silence that sets this off. A reader evicted while its stream keeps
  delivering, which is workaround 10, is not found out this way.
- **Whose limit.** FastATP's. A `FrameSource` has no way to say "I have
  lost the producer and am trying", and no cheap way to ask "are you
  there, and am I current".
- **Cost.** A whole-repo fetch per quiet period per reader (five minutes
  by default), where one small request would do. On a home network
  with small repos that is cheap, and it grows with the repo.

  It was met for real in the app. Adding a service first started the
  whole user's peer again, tunnel and all. The model peer went on
  holding its connection to a peer that was no longer there, and the
  assistant was deaf until the quiet period ran out. The app now keeps
  its tunnel and the repos it serves up across that restart, so no
  reader is cut off; a real restart of the app still costs its readers
  up to the quiet period.
- **What it says.** FastATP's follower is built to keep going, which is
  right, and has no way to report that it is not getting anywhere, which
  an application that shows its own health needs. Two on-philosophy
  additions would remove the re-fetch: a source that reports a lost
  connection to whoever is driving it, and a way to ask a producer for
  its latest commit through the same source. To be raised with FastATP;
  no public issue is open yet.

### 13. A certificate store to read plain HTTP

**Built** (the `Dockerfile`).

- **What.** A peer's image carries the system's CA certificates. Peers
  read each other over plain HTTP and WebSocket inside the WireGuard
  tunnel, which is the encryption and the authentication, so no
  certificate is ever checked. But FastATP's HTTP client fails to start
  without a certificate store ("builder error"), so a peer in a minimal
  image could not fetch another peer's repo.
- **Whose limit.** FastATP's, through the HTTP library it uses.
- **Cost.** One package in the image. A service peer that reaches its
  service over https needs it anyway; a peer that only talks to other
  peers does not, and carries it regardless.
- **What it says.** Small, and found only by running in a real
  container. The error names nothing useful, which cost more than the
  fix. FastATP could build its tunnel client without a certificate
  store, or say what is missing. To be raised with FastATP; no public
  issue is open yet.

### 14. Geese speaks MCP with a client of its own

**Built** (`geese::mcp`, tested against a real server process).

- **What.** A service peer talks to its MCP server through a small
  client written for Geese (about 300 lines, stdio transport), not
  through the official Rust SDK.
- **Whose limit.** MCP's, at the bridge, and it is about custody. A
  Tool record is meant to hold what the server said its tool is, and a
  Result what the server answered. The official SDK reads both into its
  own types, and a field its types do not name is dropped: a vendor
  field on a tool, anything a newer revision of the protocol adds. A
  peer that signed that would be signing the SDK's reading. Geese's
  client hands on the JSON object the server sent, every field of it,
  and a test holds it to that with a tool carrying two fields no schema
  names.
- **Cost.** Geese owns a protocol client: the greeting, paged tool
  lists, a server's own requests and notifications arriving in the
  middle of an answer, time limits, and stopping a server the way the
  protocol asks. It offers a server nothing back (no sampling, no
  roots, no questions to the user), so the surface is small. The HTTP
  transport and its login are still to come, and may be where the SDK
  earns a place beside this.
- **What it says.** Nothing about FastATP. It is the cost of the one
  hop where a signed record's contents come from a protocol with no
  signatures: whoever sits there decides what "what the server said"
  means, and Geese's answer is "all of it".

### 15. A copy on disk is saved by fetching the whole repo again

**Built** (`Watch::start_frozen`). FastATP todo 0179. No peer in the
cast keeps a frozen copy since the rules stopped leaving the user's
peer; the finding stands for any watch that does.

- **What.** A service peer follows the user's rules in two ways at
  once. A mirror follows the stream, so an edit is seen at once, and
  it is what decisions read. A frozen repo on disk keeps the copy
  across a restart. After every change that arrives by the stream,
  Geese fetches the user's whole repo again, only to have bytes it can
  save.
- **Whose limit.** FastATP's, between Geese's own peers. The mirror
  verifies each commit and holds the present state, in memory only: it
  has no storage of its own and cannot hand back what it holds. The
  frozen repo is durable and takes only a whole repo, never the one
  commit that just arrived. Each is half of "a verified copy on my
  disk, kept current". They meet in one direction: at a restart Geese
  loads the frozen repo into the mirror. In the other, a change the
  mirror has verified reaches the disk only by asking for the whole
  repo again.
- **Cost.** One full fetch and a new subscription for every commit the
  user makes. For rules edited by a person that is nothing. It would be
  for a repo that changes often, so a watch keeps a copy only where it
  is asked to, and the calls are followed in memory. The
  two saves also leave a gap: the place the watch has reached can be
  newer than the copy on disk. Geese closes it on the safe side. A
  watch that finds its copy older than its place holds nothing until
  it reaches the user's peer, and a service peer that holds nothing
  runs nothing.
- **What it says.** FastATP already has the hard parts and the right
  idea: a host with no pen, a consumer that verifies. What is missing
  is a follower that is durable. A frozen repo that could apply a
  verified commit, or a mirror that could be given storage, would
  remove this workaround and the gap with it, and neither bends a
  tenet.

### 16. A call that may have run

**Built** (`geese::service`, refusals `failed` and `interrupted`).

- **What.** Before a call goes to the MCP server, the service peer
  leaves a note of it on its own disk. If the peer stops while the call
  is with the server, the next start finds the note and writes a
  refusal that says the call was interrupted and may have run. It is
  never run again. A server that dies or stops answering mid-call ends
  the same way, as `failed`, and the service peer exits so that it is
  started afresh with a new server.
- **Whose limit.** MCP's, at the bridge. A tool call is a request with
  no identity the server remembers: there is no way to ask "did you
  run this?" and no key that makes a second send harmless. Past the
  hop, every step is a record that either exists or does not. On the
  hop itself there is a moment when nobody can know.
- **Cost.** A small folder of notes that is not a repo, and an honest
  third outcome beside "ran" and "refused": the user is told a send or
  a delete may have happened and has to look. The choice is at most
  once. The other choice, running it again, would send the email
  twice.
- **What it says.** Nothing against FastATP, and something for the
  design: the uncertainty is confined to the one hop that is not
  records, and it is written down as a signed record the moment it is
  known. A service that was itself a peer would write its own result
  beside its own effect, and there would be no such moment.

### 17. A chat protocol with no place for "not run"

**Built** (`geese::inference::OpenAi`).

- **What.** Models are reached through the chat completions protocol,
  which every local runner and most hosted models speak. It insists on
  an answer for every tool call a model proposed before the model may
  speak again. In Geese a proposed call can be refused, or still be
  waiting for the user, and then there is no result record. For those
  the adapter writes the model a line of its own: "No result: this call
  was not run."
- **Whose limit.** The model protocol's, at the bridge. It assumes
  whoever asked also ran every call.
- **Cost.** One sentence the model is shown that is in no record. It is
  fixed text, decided by which proposed calls have no carried result,
  so it can be rebuilt from the records exactly. It is only for a call
  nobody has answered. A call the service peer refused is different:
  the concierge carries the signed refusal to the model the way it
  carries a result, the model is told why in the service peer's own
  words, and a trace checks that those words are the ones the service
  signed.
- **What it says.** Nothing about FastATP. The same adapter is where a
  model's sloppiness is caught: arguments that are not JSON, two calls
  under one id, a tool that was never offered. Each ends the request in
  a signed error and never in a call.

### 18. Knowing a list of records is whole

**Built** (`geese::concierge`, reading `here.geese.status`).

- **What.** A service peer offers its tools as one record each. The
  concierge copies the whole list into its first request to the model.
  A reader that arrives while the list is being written sees part of
  it, and nothing in a repo says "there are more coming". The first
  end to end run did exactly that: the model was offered no tools,
  because the concierge read the service's repo between its first
  commit and its tools. So the concierge waits until the service's
  status record is there and the repo holds as many tool records as the
  status says the service offers.
- **Whose limit.** FastATP's, kept from the sync spec on purpose. Many
  records can go in one commit (`apply_writes`), and a commit is all or
  nothing, but a commit has a limit on how many paths it changes. A
  server with more tools than that cannot publish them in one. So "this
  set is complete" has to be said in a record whatever the size.
- **Cost.** One count compared on every read, and a wait measured in
  milliseconds at start. A tool whose definition changes while the
  count stays the same can be read old; the call then names the old
  record by hash and the service peer refuses it as changed.
- **What it says.** Not a gap. A repo is a set of records with one
  signed head, and a reader gets a consistent set at every head. What
  it does not get is the writer's intent, and a count in a record is a
  cheap way to sign that too.

### 19. Tool names a model can say

**Built** (`geese::concierge::shown_names`).

- **What.** A model names the tool it wants by name alone, and the chat
  protocols take only letters, digits, `_` and `-`, at most 64. MCP
  servers name tools more freely, and two services may both have a
  `search`. So the model is shown each tool under a name made for it:
  other characters become `_`, a name two services share gets the
  operator's name for its service in front, and anything that still
  clashes is numbered. The call the concierge writes carries the
  service's own name and the tool record's address and hash.
- **Whose limit.** The model protocols'. Between peers a tool is an
  address and a hash and needs no name at all.
- **Cost.** A name in the conversation that the service never used.
  Both are in the signed request, side by side: the shown name, and the
  tool's own definition with its own name. A trace checks the call
  against that pair.
- **What it says.** Nothing about FastATP, and one more place where an
  address with a hash made a naming problem small.

### 20. The first hello is carried by the user's browser

**Built** (`geese::connect`, `geese::page`, `geese::door`). It replaced
a folder of cards that every peer of an install wrote to and read from,
which no service running a peer of its own could ever have shared.

- **What.** A peer that reads another needs four things nobody can know
  before that peer first starts: its DID, the public key of its
  WireGuard interface, where to send to, and the DID of the repo kept
  for the reader. Geese calls that a hello, and a browser carries one
  each way between two pages (see "A service is connected the way you
  sign up to one" above).
- **Whose limit.** FastATP's, between Geese's own peers. A `did:key` is
  a name that proves who signed something and says nothing about where
  its owner is. A capability record carries a reader's WireGuard key to
  the producer, but that is one direction, and it is written after the
  two have met. Nothing in FastATP is the first hello. A `did:web` peer
  would say where it is, by needing a domain and a public web address,
  and nothing in Geese is public.
- **Cost.** Four, and each is plain on the pages themselves.
  - The first hello is believed because the user pressed a button. The
    service's page shows the DID that asks and the user's own Geese
    shows its DID, and the user is asked to compare them. Nothing
    checks that for them.
  - Each page is on its peer's loopback address. One browser has to
    reach both, so today the peers share a machine, or a test takes
    each step in the container that serves it. A service running its
    own peer would serve its page on its own domain, over HTTPS, and
    the user's side would not change.
  - The user's peer connects when it starts. It waits at its front
    door until the model and every service in its config are
    connected, and adding or dropping a name is an edit to that file
    and a restart. A service peer and a model peer need no restart:
    they are connected, disconnected and connected again as they run.
  - A hello is not signed. A signature would add nothing: a stranger
    signs a hello for a key of its own just as well. What ties the
    answer to the question is the one-time value the user's peer made.
- **What it says.** The handshake is small and is the same for a model,
  a service and, in time, a service's real peer. What is missing is
  that FastATP does not say what an introduction between two key-named
  peers holds (a DID, a tunnel key, an address, the repo meant for the
  other side) or give it one format, so that two FastATP applications
  are introduced the same way and a QR code or a pasted line would do
  as well as a redirect. How it travels stays outside FastATP, as it
  should: an introduction is an act of a person, never of the network.
  Todo 0181 in FastATP's tracker.

### 21. A peer is not told when its own repo changes

**Built** (`geese::shelf`, `geese::user`).

- **What.** The concierge is a loop inside the user's peer. It works on
  asks, and the asks are in a repo that same peer writes. A reader of
  another peer's repo is told of every commit by the firehose. The
  owner of a repo has no such thing: the handle that writes a record
  says nothing to the rest of the process. So the code that signs an
  ask also rings a bell (`User::asked`), and the loop wakes on it. The
  loop reads followed repos and its own through one type, `Shelf`, so
  nothing else in it knows which kind it has.
- **Whose limit.** FastATP's, between parts of one peer. The only way
  to a hosted repo's stream is `PeerServer::subscribe`, which takes a
  reader's request and asks the reader gate who is calling. An owner
  that used it would pose as a reader of its own repo and decode frames
  of records it just wrote.
- **Cost.** Small, and one sharp edge: the bell is rung by the code
  that writes, not by the repo. A second writer of asks that forgot to
  ring it would leave the loop asleep until something else woke it. A
  test caught exactly that when it deleted an ask through the handle
  and not through `User::take_back`.
- **What it says.** This is the plumbing FastATP leaves to the
  application, and Geese's answer is twenty lines. But every peer that
  acts on its own records will write the same twenty, and get the same
  edge. A handle that could hand out "this repo has a new commit" to
  its owner, with no gate and no frames, would close it. Todo 0182 in
  FastATP's tracker.
- **What was given up.** Before this, the concierge was a peer with a
  key of its own, and the user's peer followed it. A concierge that was
  broken into could ask for calls and could not approve one. Now the
  loop runs in the process that holds the user's keys, so that line is
  inside one program and no longer between two machines. What was
  gained: one peer and one tunnel pair fewer (the desks it kept are
  now the user's peer's), and
  nothing in the install delegates for the user from somewhere the user
  is not.

### 22. A loopback port to read through a tunnel that is not the kernel's

**Built** (`geese::userspace`, `Userspace::forward`).

- **What.** To read another peer's repo through a tunnel run in the
  process, Geese listens on a loopback port the system picks, carries
  every connection made to it into the tunnel, and gives FastATP's
  source that loopback address. One forwarder per repo read, gone when
  the source is.
- **Whose limit.** FastATP's. `WebSocketSource` takes a URL and dials it
  through the operating system, stream and checkpoint both. A
  connection through an in-process tunnel is a value, not an address
  the kernel can reach, and the source cannot be handed one.
- **Cost.** While a forwarder listens, any program on the machine can
  read through the tunnel as this peer. A kernel interface allows
  exactly that too, so nothing is lost against today. What is lost is
  the gain: an in-process tunnel could have been one only this process
  can use.
- **What it says.** The reconnecting, the cursor and the checkpoint are
  worth keeping as FastATP's, which is why Geese did not write a source
  of its own. A source that takes a connector (host and port in, a
  stream out) would remove the forwarder and close the gap. Todo 0183
  in FastATP's tracker.

### 23. A container's port carried to a peer's own page

**Built** (`docker/standin`, the entrypoint of the `standin` images).

- **What.** A model peer or a service peer in a container runs `socat`
  beside the peer: one port on the container's own address is carried
  to the page on the container's loopback, and Docker publishes that
  port on the user's loopback only. Each such container is on a Docker
  network of its own, so no other container is on that address.
- **Whose limit.** Docker's. A peer serves its page on loopback because
  what is typed there is a secret, and a published port arrives at the
  container's own address, never its loopback. The peer's code is not
  changed: it still refuses any address that is not loopback, and any
  request that names another host.
- **Cost.** One more program in the image, and the page is as private
  as the Docker network is. A peer that runs on a machine of its own
  has no such part.
- **What it says.** Nothing about FastATP. The page is not a peer
  talking to a peer: it is where a person meets a service, as a login
  page is.

### 24. A registry entry says how to run a server, and Geese does not take its word

**Built** (`geese::registry`).

- **What.** To add a service, Geese asks an MCP registry for a server by
  name. Of the entry it uses the package's name, its version, and the
  names of the environment variables the server reads. It builds the
  command itself (`npx -y name@version` or `uvx name==version`), holds
  the name and version to the letters such things are made of, and
  refuses a path, a URL, an option, a range or a tag. What the entry
  says of how to run it (`runtimeHint`, `runtimeArguments`) is not
  read.
- **Whose limit.** MCP's. A server is a program somebody else wrote,
  fetched at the moment it is started, and a registry entry is that
  somebody's description of it. A peer would be a DID and a signed repo
  of the tools it offers: there would be nothing to fetch and nothing
  to run.
- **Cost.** Servers that must be started with an argument, that are
  offered only at a URL, or that come as a container image cannot be
  added yet. The package is fetched from npm or PyPI each time the
  container starts, so the service peer needs a way out to those, and
  starts as slowly as the download. The version is pinned; the
  package's own dependencies are whatever its author left loose.
- **What it says.** Where the program runs is the part Geese can do
  something about: in one container, with one service's secret and
  nothing else of the user's. That is the argument for the peer design
  made by the thing it replaces.

