<script>
  import * as api from './api.js';
  import Call from './Call.svelte';

  /** One thing the user asked, and everything done about it. */
  let { asked, onchange } = $props();

  let busy = $state(false);
  let refused = $state('');

  const badges = {
    asked: ['asked', ''],
    working: ['working', 'wait'],
    done: ['answered', 'good'],
    stopped: ['stopped', 'bad'],
  };
  const badge = $derived(badges[asked.state] ?? [asked.state, '']);

  async function takeBack() {
    busy = true;
    refused = '';
    try {
      await api.takeBack(asked.key);
      await onchange?.();
    } catch (error) {
      refused = error.message;
    } finally {
      busy = false;
    }
  }
</script>

<article class="card stack">
  <div class="row spread">
    <span class="muted small">{api.when(asked.createdAt)}</span>
    <span class="row">
      <span class="badge {badge[1]}">{badge[0]}</span>
      <button
        class="quiet danger"
        disabled={busy}
        onclick={takeBack}
        title="Delete the ask from your repo. Calls made for it that have not run are withdrawn."
      >
        Take back
      </button>
    </span>
  </div>
  <p class="words">{asked.words}</p>

  {#if asked.answer !== null}
    <div class="answer">
      <p class="said">{asked.answer}</p>
      {#if asked.model}<p class="small muted">Said by the model {asked.model}.</p>{/if}
    </div>
  {:else if asked.detail}
    <p class="small" class:trouble={asked.state === 'stopped'} class:muted={asked.state !== 'stopped'}>
      {asked.detail}
    </p>
  {/if}
  {#if refused}<p class="trouble small" role="alert">{refused}</p>{/if}

  {#if asked.calls.length}
    <div class="calls stack">
      {#each asked.calls as call (call.call.uri)}
        <Call {call} {onchange} signs={false} />
      {/each}
    </div>
  {/if}
</article>

<style>
  .words {
    font-size: 1.05rem;
    white-space: pre-wrap;
    word-break: break-word;
  }

  .answer {
    padding-left: 0.75rem;
    border-left: 3px solid var(--primary);
  }

  .said {
    white-space: pre-wrap;
    word-break: break-word;
  }

  .calls {
    padding-top: 0.75rem;
    border-top: 1px solid var(--border);
  }
</style>
