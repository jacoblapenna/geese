// The user's peer's JSON interface. Every change the page makes is one
// of these requests, and the peer signs: the page never holds a key.

async function send(method, path, body) {
  const init = { method, headers: {} };
  if (body !== undefined) {
    init.headers['content-type'] = 'application/json';
    init.body = JSON.stringify(body);
  }
  let answer;
  try {
    answer = await fetch(path, init);
  } catch {
    throw new Error('Your peer did not answer. Is it still running?');
  }
  let said = null;
  try {
    said = await answer.json();
  } catch {
    // an answer with no JSON in it has only its status to go by
  }
  if (!answer.ok) {
    throw new Error(said?.error ?? `Your peer refused (${answer.status}).`);
  }
  return said;
}

const service = (name) => `./api/services/${encodeURIComponent(name)}`;

export const state = () => send('GET', './api/state');
export const ask = (words) => send('POST', './api/asks', { words });
export const takeBack = (key) => send('DELETE', `./api/asks/${encodeURIComponent(key)}`);
export const setRules = (name, rules) => send('PUT', `${service(name)}/rules`, rules);
export const dropRules = (name) => send('DELETE', `${service(name)}/rules`);
export const approve = (name, call, approved) =>
  send('POST', `${service(name)}/approvals`, { call, approved });
export const trace = (call) => send('POST', './api/trace', { call });

/** A DID, short enough to read: its start and its end. */
export function short(did) {
  if (typeof did !== 'string' || did.length <= 24) return did ?? '';
  return `${did.slice(0, 14)}…${did.slice(-6)}`;
}

/** When something was signed, in the reader's own time. */
export function when(stamp) {
  const at = new Date(stamp);
  if (Number.isNaN(at.getTime())) return '';
  return at.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

/** A value as the text a person would read. */
export function shown(value) {
  if (value === null || value === undefined) return '';
  return typeof value === 'string' ? value : JSON.stringify(value, null, 2);
}
