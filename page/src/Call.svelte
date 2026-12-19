<script>
  import * as api from './api.js';

  /** One tool call, and the words that led to it when shown by itself. */
  /**
   * `signs` is whether this showing of the call carries the buttons: a
   * call that waits is shown once with them, at the top of the page.
   */
  let { call, words = '', signs = true, onchange } = $props();

  let busy = $state(false);
  let refused = $state('');
  let walked = $state(null);

  const badges = {
    done: ['ran', 'good'],
    refused: ['refused', 'bad'],
    approved: ['signed, not run yet', 'wait'],
    denied: ['you said no', 'bad'],
    waiting: ['waits on you', 'wait'],
    running: ['with the service', ''],
  };
  const badge = $derived(badges[call.state] ?? [call.state, '']);

  const steps = {
    ask: 'You asked',
    request: 'The concierge asked the model',
    proposal: 'The model proposed',
    tool: 'The service offered the tool',
    call: 'The concierge wrote the call',
  };

  async function sign(approved) {
    busy = true;
    refused = '';
    try {
      await api.approve(call.service, call.call, approved);
      await onchange?.();
    } catch (error) {
      refused = error.message;
    } finally {
      busy = false;
    }
  }

  async function walk() {
    if (walked) {
      walked = null;
      return;
    }
    busy = true;
    refused = '';
    try {
      walked = await api.trace(call.call);
    } catch (error) {
      refused = error.message;
    } finally {
      busy = false;
    }
  }
</script>

<article class="stack">
  <div class="row spread">
    <span>
      <code>{call.tool}</code>
      <span class="muted">on {call.service}</span>
    </span>
    <span class="badge {badge[1]}">{badge[0]}</span>
  </div>

  {#if words}<p class="small muted">For: “{words}”</p>{/if}
  <pre aria-label="Arguments">{api.shown(call.arguments)}</pre>

  {#if call.needsYou && !signs}
    <p class="small muted">It waits for your signature, at the top of this page.</p>
  {:else if call.needsYou}
    <div class="row">
      <button class="primary" disabled={busy} onclick={() => sign(true)}>Approve and sign</button>
      <button disabled={busy} onclick={() => sign(false)}>Deny</button>
      <span class="muted small">
        Your signature is for this exact call. The service runs nothing without it.
      </span>
    </div>
  {/if}

  {#if call.result !== null}
    <div>
      <p class="small muted">{call.isError ? 'The tool said it failed:' : 'The tool said:'}</p>
      <pre class:trouble={call.isError}>{call.result}</pre>
    </div>
  {/if}
  {#if call.refusal}
    <p class="small trouble">
      Refused by the service ({call.refusal.reason}): {call.refusal.detail}
    </p>
  {/if}

  <div class="row">
    <button class="quiet" disabled={busy} onclick={walk} aria-expanded={walked !== null}>
      {walked ? 'Hide the trail' : 'Walk it back to your words'}
    </button>
  </div>
  {#if refused}<p class="trouble small" role="alert">{refused}</p>{/if}

  {#if walked}
    <ol class="trail">
      {#each walked.steps as step (step.step)}
        <li>
          <div class="row spread">
            <strong>{steps[step.step] ?? step.step}</strong>
            <span class="signed small mono" title={step.signedBy}>
              signed by {api.short(step.signedBy)}
            </span>
          </div>
          <pre>{api.shown(step.says)}</pre>
        </li>
      {/each}
    </ol>
    <p class="small muted">
      Read from the proofs on your own disk, each checked against the key of the peer that signed
      it. No other peer was asked.
    </p>
  {/if}
</article>

<style>
  article + :global(article) {
    border-top: 1px solid var(--border);
    padding-top: 0.75rem;
  }

  .trail {
    display: grid;
    gap: 0.6rem;
    margin: 0;
    padding-left: 1.25rem;
  }

  .trail pre {
    margin-top: 0.25rem;
  }
</style>
