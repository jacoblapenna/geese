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

> **Work in progress.** Geese does not run yet. This repository holds the
> design's rules and the brand; the code arrives one pull request at a time.

Geese is a personal executive assistant you host yourself, built on
[FastATP](https://github.com/jacoblapenna/fastatp).

- **The model never holds a credential.** A model can only propose. Each
  tool call is a signed record, checked against a capability before any
  service acts on it.
- **Capabilities are declarative, and they are signed records too.** Each
  service you connect has its own: which tools may run, which need an
  approval you sign with a key the agent does not have, and the
  housekeeping, such as how long its chain of custody is kept.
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
| You | Hold your own key, grant each service its capability, and sign approvals for what needs one. |
| The concierge | Delegates for you. A loop with a key of its own, no credentials and no model. |
| A service peer, one per service | Turns one MCP server into signed records, and is the only place that service's token lives. |
| A model | A service peer like any other: it answers inference requests with proposals. |

Nothing is public. Every pair of peers that talks does so over a tunnel,
and service peers never reach each other.

## The name

The peers of a goose are geese.

## License

[MIT](LICENSE)
