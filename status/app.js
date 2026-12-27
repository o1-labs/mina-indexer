// Mina Indexer status page. No build step and no dependencies: it reads
// data/config.json, then the live indexer, the published daily check results,
// data/roadmap.json and the GitHub releases.
'use strict';

const LIVE_EVERY_MS = 30 * 1000;
const SUMMARY_EVERY_MS = 5 * 60 * 1000;
// a daily check older than this is shown as stale
const CHECK_STALE_MS = 36 * 3600 * 1000;

const $ = (id) => document.getElementById(id);

function el(tag, attrs, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(attrs || {})) {
    if (key === 'class') node.className = value;
    else node.setAttribute(key, value);
  }
  for (const child of children.flat()) {
    if (child == null) continue;
    node.append(child instanceof Node ? child : String(child));
  }
  return node;
}

function setBadge(node, kind, text) {
  node.className = 'badge' + (kind ? ' ' + kind : '');
  node.textContent = text;
}

const number = (n) => (typeof n === 'number' ? n.toLocaleString('en-US') : '–');

function age(seconds) {
  if (typeof seconds !== 'number' || seconds < 0) return '–';
  if (seconds < 90) return `${Math.round(seconds)} s`;
  if (seconds < 90 * 60) return `${Math.round(seconds / 60)} min`;
  if (seconds < 48 * 3600) return `${Math.round(seconds / 3600)} h`;
  return `${Math.round(seconds / 86400)} days`;
}

function when(iso) {
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return '';
  return `${age((Date.now() - t) / 1000)} ago`;
}

async function getJson(url, options) {
  const response = await fetch(url, Object.assign({ cache: 'no-store' }, options));
  // /readyz answers 503 with a JSON body while the indexer is not ready
  const body = await response.json();
  return { ok: response.ok, status: response.status, body };
}

// ---------- live ----------

async function refreshLive(config) {
  const badge = $('ready-badge');
  try {
    const { body } = await getJson(`${config.api}/readyz`);
    $('tip-height').textContent = number(body.tip_height);
    $('tip-age').textContent = age(body.tip_age_seconds);
    if (body.ready) {
      setBadge(badge, 'pass', 'Ready');
      $('ready-text').textContent = body.caught_up_with_source && body.tip_age_seconds > body.max_lag_seconds
        ? 'At the newest block published; the chain itself is slow.'
        : 'Serving the chain tip.';
    } else {
      setBadge(badge, 'fail', 'Not ready');
      $('ready-text').textContent = body.status ? `Status: ${body.status}.` : 'Behind the chain tip.';
    }
  } catch (e) {
    setBadge(badge, 'fail', 'Unreachable');
    $('ready-text').textContent = 'The indexer did not answer.';
  }
  $('live-updated').textContent = `Updated ${new Date().toLocaleTimeString()}`;
}

async function refreshVersion(config) {
  try {
    const { body } = await getJson(`${config.api}/graphql`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ query: '{ version dbVersion }' }),
    });
    $('version').textContent = body.data.version;
    $('db-version').textContent = body.data.dbVersion.split('-')[0];
  } catch (e) { /* keep the dashes */ }
}

async function refreshSummary(config) {
  try {
    const { ok, body } = await getJson(`${config.api}/summary`);
    if (!ok) return;
    $('s-epoch').textContent = number(body.epoch);
    $('s-accounts').textContent = number(body.totalNumAccounts);
    $('s-zkapps').textContent = number(body.totalNumZkappAccounts);
    $('s-blocks').textContent = number(body.totalNumBlocks);
    $('s-commands').textContent = number(body.totalNumUserCommands);
    $('s-snarks').textContent = number(body.totalNumSnarks);
    $('summary').hidden = false;
  } catch (e) { /* the summary is optional */ }
}

// ---------- daily checks ----------

const RESULT_TEXT = { pass: 'Pass', fail: 'Fail', inconclusive: 'Inconclusive' };

async function renderCheck(config, check) {
  const badge = el('span', { class: 'badge' }, 'No result yet');
  const summary = el('p', { class: 'summary' });
  const meta = el('p', { class: 'muted' });
  const history = el('div', { class: 'history', 'aria-hidden': 'true' });
  const card = el('article', { class: 'check card' },
    el('div', { class: 'check-head' }, el('h3', {}, check.title), badge),
    el('p', { class: 'muted' }, check.text),
    summary, history, meta);
  $('checks').append(card);

  let result;
  try {
    const { ok, body } = await getJson(`${config.checks}/${check.id}.json`);
    if (!ok) return;
    result = body;
  } catch (e) {
    return;
  }

  const kind = result.result === 'pass' ? 'pass' : result.result === 'fail' ? 'fail' : '';
  setBadge(badge, kind, RESULT_TEXT[result.result] || result.result);
  summary.textContent = result.summary || '';
  const stale = Date.now() - Date.parse(result.finished_at) > CHECK_STALE_MS;
  meta.textContent = `Last run ${when(result.finished_at)}` + (stale ? ' (no run since; stale)' : '');
  for (const run of (result.history || []).slice(-14)) {
    history.append(el('span', { class: run.result, title: `${run.date}: ${run.result}` }));
  }
}

// ---------- roadmap ----------

const COLUMN_BADGE = { done: 'pass', active: 'active', next: '' };

function renderRoadmap(roadmap) {
  $('roadmap-updated').textContent = roadmap.updated ? `Updated ${roadmap.updated}` : '';
  for (const column of roadmap.columns) {
    const items = column.items.map((item) => el('li', {},
      el('div', { class: 'item-title' }, item.title),
      item.text ? el('p', { class: 'item-text' }, item.text) : null,
      item.links && item.links.length
        ? el('div', { class: 'item-links' }, item.links.map((link) => el('a', { href: link.url }, link.label)))
        : null));
    $('roadmap').append(el('div', { class: 'column card' },
      el('h3', {}, column.title, el('span', { class: 'badge ' + (COLUMN_BADGE[column.status] || '') }, String(column.items.length))),
      el('ul', {}, items)));
  }
}

// ---------- releases ----------

async function renderReleases(config) {
  const list = $('releases');
  try {
    const { ok, body } = await getJson(`https://api.github.com/repos/${config.repo}/releases?per_page=4`);
    if (!ok || !Array.isArray(body) || !body.length) throw new Error('no releases');
    list.replaceChildren(...body.map((release) => el('li', {},
      el('a', { href: release.html_url }, release.name || release.tag_name),
      el('span', { class: 'muted small' }, (release.published_at || '').slice(0, 10)))));
  } catch (e) {
    list.replaceChildren(el('li', {}, el('a', { href: `https://github.com/${config.repo}/releases` }, 'Releases on GitHub')));
  }
}

// ---------- page ----------

function setupTheme() {
  $('theme').addEventListener('click', () => {
    const next = document.documentElement.getAttribute('data-theme') === 'dark' ? 'light' : 'dark';
    document.documentElement.setAttribute('data-theme', next);
    try { localStorage.setItem('theme', next); } catch (e) {}
  });
}

async function main() {
  setupTheme();
  const config = (await getJson('data/config.json')).body;

  $('network').textContent = config.network;
  $('ep-graphql').textContent = `${config.api}/graphql`;
  $('ep-rest').textContent = `${config.api}/summary`;
  $('footer-indexer').append(...config.links.map((link) => el('a', { href: link.url }, link.label)));
  $('cta-graphiql').href = `${config.api}/graphql`;

  refreshLive(config);
  refreshVersion(config);
  refreshSummary(config);
  setInterval(() => refreshLive(config), LIVE_EVERY_MS);
  setInterval(() => refreshSummary(config), SUMMARY_EVERY_MS);

  for (const check of config.checks_list) renderCheck(config, check);
  renderRoadmap((await getJson('data/roadmap.json')).body);
  renderReleases(config);
}

main();
