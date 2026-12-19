# Contributing to Geese

Thanks for considering a contribution. Geese is young and its design is
still being built out, so please open an issue before starting anything
large.

## Read first

1. [`README.md`](README.md): what Geese is.
2. [`AGENTS.md`](AGENTS.md): the rules the design must keep. If you work
   with an AI coding agent, seed it with this file before it writes a line.

## The one rule

**Every pull request states which of the design's rules it serves.** The
pull request template asks for it. A change that breaks a rule is wrong
until the rule itself is deliberately changed, in the open, in an issue. It
is never worked around silently in code.

Geese never changes FastATP to make itself work. If something cannot be
composed from FastATP as released, that is an issue for
[FastATP](https://github.com/jacoblapenna/fastatp/issues).

## What gates a merge

The checks are the only gate. Run what CI runs before you push:

```bash
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo llvm-cov --locked --workspace --all-targets --ignore-filename-regex 'examples/' --fail-under-lines 85
tests/tunnel/run.sh
tests/install/run.sh
cargo xtask brand
cargo deny --locked check
```

`cargo test --locked --workspace` runs the tests alone. The coverage and
dependency checks need two tools, at the versions `.github/workflows/test.yml`
names:

```bash
cargo install --locked --version 0.9.4 cargo-llvm-cov
cargo install --locked --version 0.22.3 cargo-deny
```

The dashboard's page is the one part that is not Rust. Its source is in
`page/` (Svelte), and what it builds to is committed in
`crates/geese/page/`, which the binary embeds: building or running Geese
needs no Node. If you change the page, build it and commit both. CI
builds it again and fails if the two differ.

```bash
cd page
npm ci --ignore-scripts
npm run build
```

To look at the page against a whole install, with the stand-in model and
server and nothing else to set up, run this and open the address it
prints. It runs until you stop it.

```bash
GEESE_PAGE_PORT=8080 cargo test -p geese --test peer -- --ignored --nocapture
```

`tests/tunnel/run.sh` and `tests/install/run.sh` need Docker with Compose
and a Linux kernel with WireGuard (`sudo modprobe wireguard` loads it, if
your machine has not); the second also needs `jq`. The first runs three
peers in containers on a real tunnel, and the second a whole install from
config files. Each removes its containers, network and volume when it is
done. The images they built (`geese-tunnel-test`, `geese-install-test`)
and the base images they pulled stay in Docker.

The Rust toolchain is pinned by `rust-toolchain.toml`, every crate by
`Cargo.lock`, and the container images by digest in the `Dockerfile`. Geese depends on FastATP as released on crates.io, never on
a checkout of it.

An automated review should run on every pull request. It is advisory: no
finding, on its own, blocks a merge, and you may disagree with any of them.
What it asks of you is an answer. Before a maintainer reads your pull
request, the tests pass and every review thread has a reply and is
resolved: either the fix, or one or two sentences on why you are leaving
it. Pushing a fix can draw new comments; answer those too.

If no automated review ran on yours, say so in the pull request.

## Conventions

Examples, tests and docs use generic identifiers only (`example.com`,
`com.example.*`). The one exception is Geese's own record types, which
are named under `here.geese.*` in every install (see `NAMESPACE` in
`crates/geese/src/lib.rs`).
Keys, repos and service tokens are machine state and are never committed.

## Findings

[`FINDINGS.md`](FINDINGS.md) is part of the product. If your change works
around something, or shows the peer design doing a thing plainly better
than an agent with every key, add the entry in the same pull request.

## Reporting

- Bugs and features: GitHub issues, using the templates.
- Security: see [`SECURITY.md`](SECURITY.md). Please don't open a public
  issue for a vulnerability.
- Conduct: see [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).
