# AGENTS.md: seed for AI coding agents working on Geese

You are an AI coding agent about to work on Geese. Load this file before
writing code.

Geese is a self-hosted personal assistant built on
[FastATP](https://github.com/jacoblapenna/fastatp). It is an application,
and it exists to show a design: an agent whose every tool call is a signed
record, and whose every secret is quarantined. Code that works but breaks
the design is wrong.

## Push back

If a request breaks one of the rules below, do not quietly build it and do
not quietly refuse. Name the rule, say what the request is trying to
achieve, and propose a shape that keeps the rule. Argue once, clearly. If
you are overruled with a considered decision, record the disagreement in
the pull request and proceed.

## The rules

1. **The model never holds a credential.** A model proposes; it does not
   act. Its output becomes tool calls only after the concierge has checked
   each one against a capability.
2. **A service's token lives in one container and crosses one wire**, from
   that container to that service. It never passes through the user's peer,
   the concierge or a model. Docs promise that and no more.
3. **No key is delegated.** A repo is written by one key, its owner's.
   Delegation is a record naming who may ask for what, never a shared key.
4. **Records, not calls.** Past a service peer's own MCP hop, nothing is a
   call. Peers exchange signed records and wait on subscriptions.
5. **Default is deny.** Every tool needs the user's signed approval until the
   user relaxes it. An MCP server's own "read-only" label is its claim, not
   a fact.
6. **Absence is revocation.** With no rules record from the user for a
   service, nothing is written where that service reads. One piece of
   code, the gate, does all such writing, and it reads the user's rules
   before each write. The service peer does not check the rules itself:
   what that gives up is in [`FINDINGS.md`](FINDINGS.md), under "A
   service is told only what the user let through".
7. **No default hostnames.** Every service, model endpoint and peer address
   is the operator's configuration.
8. **Nothing is public.** Every pair of peers that talks does so over a
   tunnel. Service peers never reach each other.
9. **The model is replaceable.** A model is a service peer. Nothing outside
   an inference peer knows which model it is, and a local model always
   works.
10. **No per-service code in the service peer.** It is one image that turns
    any MCP server into signed records.

## Red flags

| If you find yourself writing | Stop and propose |
| --- | --- |
| A token, API key or password read anywhere but its own service peer | The token stays in that container. Other peers ask by record. |
| The concierge or a model calling a service directly | A Call record the service peer follows, and a Result record back. |
| A tool call that runs without a capability check | Check it against the capability in the user's repo, and refuse by default. |
| A write to a repo a service reads, anywhere but the gate | Hand the call to the gate, which reads the user's rules first. |
| A shared signing key, or one peer writing another's repo | A record in the owner's repo naming what the other may do. |
| A hostname, port or model name as a default | A required setting, with `example.com` in the docs. |
| A peer listening on `0.0.0.0` or a public address | A tunnel between the two peers that need it. |
| An `if service == ...` branch in the service peer | Configuration for that MCP server. |
| A change to the `fastatp` crate to make Geese work | Compose around it and write the gap up in `FINDINGS.md`. If composing is impossible, open an issue on FastATP. |

## Ground rules

- Geese is Rust, on the `fastatp` crate as released on crates.io. It never
  vendors or patches it, and never depends on a checkout of it.
- One binary. Every peer is `geese` with a different configuration.
- No `unsafe` code. The workspace forbids it.
- A peer returns its errors. No `unwrap`, `expect` or `panic!` outside
  tests: a peer that panics stops answering.
- A workaround is written up in [`FINDINGS.md`](FINDINGS.md) in the same
  pull request that adds it, and so is anything the peer design made
  plainly better. A piece that exists only because a service speaks MCP
  says so where the user meets it.
- Examples, tests and docs use generic identifiers only (`example.com`,
  `com.example.*`).
- Keys, repos and tokens are machine state. They are never committed and
  never logged.
- The brand's SVGs are written by `cargo xtask brand --write`. Change the
  drawing in `xtask/src/brand.rs`.
