<script>
  import { onMount } from 'svelte';
  import * as api from './api.js';
  import Asked from './Asked.svelte';
  import Call from './Call.svelte';
  import Service from './Service.svelte';

  /** What the user's peer holds, as it last said. */
  let held = $state(null);
  /** Why the last look failed, if it did. */
  let unreachable = $state('');
  let words = $state('');
  let asking = $state(false);
  let refused = $state('');

  /** Looks are numbered as they start, and the newest answer shown wins. */
  let started = 0;
  let shown = 0;

  async function look() {
    const mine = ++started;
    try {
      const seen = await api.state();
      // an answer that a later look's answer has overtaken is out of
      // date; a slow one that nothing has overtaken is still the news
      if (mine < shown) return;
      shown = mine;
      held = seen;
      unreachable = '';
    } catch (error) {
      if (mine >= shown) unreachable = error.message;
    }
  }

  onMount(() => {
    look();
    const timer = setInterval(look, 1000);
    return () => clearInterval(timer);
  });

  async function ask(event) {
    event.preventDefault();
    if (!words.trim() || asking) return;
    asking = true;
    refused = '';
    try {
      await api.ask(words);
      words = '';
      await look();
    } catch (error) {
      refused = error.message;
    } finally {
      asking = false;
    }
  }

  const asks = $derived(held?.asks ?? []);
  const services = $derived(held?.services ?? []);
  /** Every call that waits on a signature, oldest first. */
  const waiting = $derived(
    asks
      .flatMap((asked) => asked.calls.map((call) => ({ call, words: asked.words })))
      .filter(({ call }) => call.needsYou)
      .sort((one, other) => one.call.createdAt.localeCompare(other.call.createdAt)),
  );
  const peers = $derived(
    held
      ? [
          { name: 'Concierge', reading: held.concierge.report },
          { name: 'Model', reading: held.model },
        ]
      : [],
  );
  const kept = $derived((held?.archive.repos ?? []).reduce((sum, repo) => sum + repo.bytes, 0));

  function size(bytes) {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  }
</script>

<header>
  <picture>
    <source srcset="./lockup-light.svg" media="(prefers-color-scheme: light)" />
    <img src="./lockup-dark.svg" alt="Geese" height="36" />
  </picture>
  <p class="muted small">
    Served by your own peer, to this machine only. It signs; this page never holds a key.
  </p>
</header>

{#if unreachable}
  <p class="banner trouble" role="alert">{unreachable}</p>
{/if}

<main>
  <div class="stack">
    <form class="card stack" onsubmit={ask}>
      <h2><label for="words">Ask</label></h2>
      <textarea
        id="words"
        rows="3"
        bind:value={words}
        placeholder="What do you want done?"
        disabled={asking}
      ></textarea>
      <div class="row spread">
        <span class="muted small">Your words are signed by your peer and become a record.</span>
        <button class="primary" disabled={asking || !words.trim()}>Sign and ask</button>
      </div>
      {#if refused}<p class="trouble small" role="alert">{refused}</p>{/if}
    </form>

    {#if waiting.length}
      <section class="card stack needs" aria-live="polite">
        <h2>Needs your signature ({waiting.length})</h2>
        {#each waiting as { call, words } (call.call.uri)}
          <Call {call} {words} onchange={look} />
        {/each}
      </section>
    {/if}

    <section class="stack">
      <h2>What you asked</h2>
      {#if held === null}
        <p class="muted">Reading your peer…</p>
      {:else if asks.length === 0}
        <p class="muted">Nothing yet.</p>
      {/if}
      {#each asks as asked (asked.ask.uri)}
        <Asked {asked} onchange={look} />
      {/each}
    </section>
  </div>

  <aside class="stack">
    <section class="stack">
      <h2>Services</h2>
      {#if held && services.length === 0}
        <p class="muted small">
          No service is set up. One is added from a terminal, with <code>geese add</code>: this
          page cannot start a container.
        </p>
      {/if}
      {#each services as service (service.name)}
        <Service {service} onchange={look} />
      {/each}
    </section>

    {#if held}
      <section class="card stack">
        <h2>Peers your peer reads</h2>
        {#each peers as { name, reading } (name)}
          <div>
            <div class="row spread">
              <span>{name}</span>
              {#if reading.trouble}
                <span class="badge bad">trouble</span>
              {:else if reading.rev}
                <span class="badge good">verified</span>
              {:else}
                <span class="badge">not reached yet</span>
              {/if}
            </div>
            <div class="mono muted" title={reading.did}>{api.short(reading.did)}</div>
            {#if reading.trouble}<p class="trouble small">{reading.trouble}</p>{/if}
          </div>
        {/each}
      </section>

      <section class="card stack">
        <h2>The trail on your disk</h2>
        {#if held.archive.trouble}
          <p class="trouble small" role="alert">{held.archive.trouble}</p>
        {:else}
          <p class="small">
            A signed proof of every record your peer has read, from
            {held.archive.repos.length}
            {held.archive.repos.length === 1 ? 'repo' : 'repos'}: {size(kept)}.
          </p>
          {#if held.archive.unproved}
            <p class="trouble small">
              {held.archive.unproved} could not be proved when read, and are not kept.
            </p>
          {/if}
        {/if}
      </section>
    {/if}
  </aside>
</main>

<style>
  header,
  main,
  .banner {
    max-width: 1180px;
    margin: 0 auto;
    padding: 0 1.25rem;
  }

  header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem;
    padding-top: 1.25rem;
    padding-bottom: 1.25rem;
  }

  header img {
    display: block;
  }

  .banner {
    margin-bottom: 1rem;
    font-weight: 600;
  }

  main {
    display: grid;
    grid-template-columns: minmax(0, 3fr) minmax(0, 2fr);
    gap: 1.5rem;
    align-items: start;
    padding-bottom: 3rem;
  }

  @media (max-width: 860px) {
    main {
      grid-template-columns: minmax(0, 1fr);
    }
  }

  textarea {
    width: 100%;
    padding: 0.6rem 0.75rem;
    resize: vertical;
  }

  .needs {
    border-color: var(--primary);
  }
</style>
