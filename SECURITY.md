# Security policy

## Reporting a vulnerability

Report privately through GitHub's security advisory form for this repository:

https://github.com/jacoblapenna/geese/security/advisories/new

Please do not open a public issue or pull request for a vulnerability. The
advisory form keeps the report private between you and the maintainer and
supports a threaded discussion.

You can expect an acknowledgement within a week. Credit is given unless you
ask otherwise.

## What counts as a security issue

Geese's whole point is where authority and secrets are allowed to be.
Anything that moves them is a security issue:

- A service's token readable outside its own service peer, or written to a
  repo, a record or a log.
- A tool call that a service peer carries out without a current capability
  that allows it, or without the signed approval the capability requires.
- A record accepted from a signer the capability does not name.
- A model's output acted on without the concierge's check.
- A peer reachable outside its tunnels, or a service peer able to reach a
  host off its allow list.
- The dashboard signing for a request from another origin.

A flaw in how records are signed or verified belongs to
[FastATP](https://github.com/jacoblapenna/fastatp/security/policy) and is
best reported there.

## Supported versions

Geese has no releases yet. Fixes land on `main`.

## Scope notes

- Geese quarantines a service's token; it does not remove it. A service
  peer must hold its token to use it, so a report that a token is present
  inside its own container is working as designed.
- Whoever controls the machine a peer runs on controls that peer's key.
  That is the design, not a finding.
