## What this changes

<!-- One paragraph. Present tense. -->

## Which rule it serves

<!-- Required. Name the rule(s) from AGENTS.md and say how. A change that
     breaks a rule needs the rule changed first, in an issue. -->

## Checks

- [ ] No credential is read, held or logged outside its own service peer
- [ ] No tool call runs without a capability check
- [ ] No default hostname, model name or public listener added
- [ ] Examples use generic identifiers only (`example.com`, `com.example.*`)
- [ ] Any workaround, and anything the peer design made plainly better, is in `FINDINGS.md`
- [ ] Every automated review thread has a reply and is resolved
