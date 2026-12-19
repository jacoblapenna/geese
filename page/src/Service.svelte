<script>
  import * as api from './api.js';

  /** One service: what it offers, and the rules the user signs for it. */
  let { service, onchange } = $props();

  /** What the user has changed and not signed yet: a mode per tool. */
  let draft = $state({});
  let otherwise = $state(null);
  let busy = $state(false);
  let refused = $state('');

  const modes = [
    ['allow', 'Allow'],
    ['ask', 'Requires approval'],
    ['block', 'Never'],
  ];

  const mode = (tool) => draft[tool.name] ?? tool.mode;
  const rest = $derived(otherwise ?? service.rules?.otherwise ?? 'ask');
  const changed = $derived(
    service.tools.some((tool) => mode(tool) !== tool.mode) ||
      (service.rules !== null && rest !== service.rules.otherwise),
  );

  /**
   * Rules signed for tools the service does not list right now. A
   * server's list changes, and a tool that comes back is held to what
   * was signed for it: signing a change to another tool keeps these.
   */
  const unlisted = $derived(
    (service.rules?.tools ?? []).filter(
      (rule) => !service.tools.some((tool) => tool.name === rule.name),
    ),
  );

  async function run(change) {
    busy = true;
    refused = '';
    try {
      await change();
      draft = {};
      otherwise = null;
      await onchange?.();
    } catch (error) {
      refused = error.message;
    } finally {
      busy = false;
    }
  }

  const sign = () =>
    run(() =>
      api.setRules(service.name, {
        tools: [
          ...service.tools.map((tool) => ({ name: tool.name, mode: mode(tool) })),
          ...unlisted.map((rule) => ({ name: rule.name, mode: rule.mode })),
        ],
        otherwise: rest,
      }),
    );
  const drop = () => run(() => api.dropRules(service.name));
</script>

<article class="card stack">
  <div class="row spread">
    <h3>{service.name}</h3>
    <span
      class="badge plain"
      title="This service is an MCP server, not a peer. Its container, its token and any login it needs exist only because of that: a service that was itself a peer would need none of them."
    >
      MCP server behind a peer
    </span>
  </div>
  <div class="mono muted" title={service.did}>{api.short(service.did)}</div>

  {#if service.trouble}
    <p class="trouble small" role="alert">Cannot be read right now: {service.trouble}</p>
  {/if}

  {#if service.status?.needs}
    <p class="small needs" role="status">
      <strong>Not running:</strong> {service.status.needs}.
    </p>
  {/if}
  {#if service.status?.login}
    <p class="small">
      <a
        href={service.status.login}
        target="_blank"
        rel="noreferrer"
        title="This page is served by the service peer itself, on the loopback address of the machine or container it runs in, and opens only in a browser there. What you type there stays with that peer: this dashboard never sees it. It exists because the service is an MCP server and not a peer."
      >
        {service.status.needs ? 'Open this service’s own page to give it' : 'This service’s own page: what its server was given'}
      </a>
    </p>
  {/if}

  {#if service.rules === null}
    <p class="small">
      <strong>No rules signed.</strong> Nothing is sent to this service until you sign some.
    </p>
  {:else}
    <p
      class="small signed"
      title="The rules are a record in your own repo, which no service reads. Your peer checks them before it writes anything this service will see."
    >
      Signed {api.when(service.rules.createdAt)}. Nothing reaches this service that they do not let through.
    </p>
  {/if}

  {#if service.tools.length === 0}
    <p class="small muted">It has listed no tools yet.</p>
  {:else}
    <ul>
      {#each service.tools as tool (tool.name)}
        <li class="row spread">
          <label for="{service.name}-{tool.name}" title={tool.description ?? ''}>
            <code>{tool.name}</code>
            {#if tool.description}<span class="small muted">{tool.description}</span>{/if}
          </label>
          <select
            id="{service.name}-{tool.name}"
            value={mode(tool)}
            disabled={busy}
            onchange={(event) => (draft[tool.name] = event.currentTarget.value)}
          >
            {#each modes as [value, label] (value)}
              <option {value}>{label}</option>
            {/each}
          </select>
        </li>
      {/each}
      <li class="row spread">
        <label for="{service.name}-otherwise" class="small muted">Any tool it adds later</label>
        <select
          id="{service.name}-otherwise"
          value={rest}
          disabled={busy}
          onchange={(event) => (otherwise = event.currentTarget.value)}
        >
          <option value="allow">Allow</option>
          <option value="ask">Requires approval</option>
          <option value="block">Never</option>
        </select>
      </li>
    </ul>
  {/if}

  {#if unlisted.length}
    <p class="small muted">
      Signed for tools it does not list now, and kept:
      {#each unlisted as rule, index (rule.name)}
        {index ? ', ' : ''}<code>{rule.name}</code> ({rule.mode})
      {/each}
    </p>
  {/if}

  {#if service.status?.unoffered.length}
    <p class="small muted">
      Not offered to the model:
      {#each service.status.unoffered as tool, index (tool.name)}
        {index ? ', ' : ''}<code title={tool.why}>{tool.name}</code>
      {/each}
    </p>
  {/if}

  <div class="row">
    <button
      class="primary"
      disabled={busy || service.tools.length === 0 || (service.rules !== null && !changed)}
      onclick={sign}
    >
      {service.rules === null ? 'Sign these rules' : 'Sign the change'}
    </button>
    {#if service.rules !== null}
      <button
        class="danger"
        disabled={busy}
        onclick={drop}
        title="Delete the rules from your repo. With none, the service refuses every call."
      >
        Stop this service
      </button>
    {/if}
  </div>
  {#if refused}<p class="trouble small" role="alert">{refused}</p>{/if}
</article>

<style>
  ul {
    display: grid;
    gap: 0.4rem;
    margin: 0;
    padding: 0;
    list-style: none;
  }

  label {
    display: grid;
    min-width: 0;
    flex: 1;
    /* a tool's name is the server's to choose, and may be one long word */
    overflow-wrap: anywhere;
  }

  li {
    flex-wrap: nowrap;
  }

  .needs {
    color: var(--plain);
  }

  a {
    color: var(--accent);
  }
</style>
