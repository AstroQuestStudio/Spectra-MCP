// Suite de fumée end-to-end pour les 23 tools MCP de Spectra — protocole
// stdio JSON-RPC réel (pas de mock), contre une page HTML locale servie en
// http (pas file://, qui n'a pas de vrai jar de cookies — voir docs/COMPARISON.md V28).
//
// IMPORTANT sur les refs [eN] : elles sont recalculées à CHAQUE capture (donc
// à chaque action réussie qui retourne un snapshot), pas seulement à la
// navigation — voir docs/COMPARISON.md, section "Limitation connue : durée de
// vie des refs". Ce test reprend systématiquement un snapshot frais juste
// avant d'utiliser une ref, plutôt que de réutiliser des refs capturées
// plusieurs actions plus tôt — c'est l'usage correct, pas une précaution
// superflue (une version antérieure de ce fichier réutilisait des refs
// obsolètes et provoquait des échecs silencieux sur le mauvais élément).
//
// Usage : node tests/smoke.mjs
// Variable d'environnement SPECTRA_EXE pour cibler un binaire précis
// (défaut : target/release/spectra-server.exe, buildé si absent).
import { spawn, execSync } from 'node:child_process';
import { createServer } from 'node:http';
import { readFileSync, mkdtempSync, writeFileSync, mkdirSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const DEFAULT_EXE = path.join(REPO_ROOT, 'target', 'release', process.platform === 'win32' ? 'spectra-server.exe' : 'spectra-server');
const EXE = process.env.SPECTRA_EXE || DEFAULT_EXE;
const FIXTURE_PAGE = path.join(__dirname, 'fixtures', 'smoke-page.html');
const UPLOAD_FIXTURE = path.join(__dirname, 'fixtures', 'upload-sample.txt');
const PROJECT = 'spectra-smoke';

let failures = 0;
function assert(cond, label) {
  console.log(`${cond ? 'PASS' : 'FAIL'} — ${label}`);
  if (!cond) failures++;
}

function sleep(ms) { return new Promise((r) => setTimeout(r, ms)); }

function serveFixture() {
  const html = readFileSync(FIXTURE_PAGE, 'utf8');
  return new Promise((resolve) => {
    const server = createServer((req, res) => {
      if (req.url === '/api/ping') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ pong: true }));
        return;
      }
      res.writeHead(200, { 'Content-Type': 'text/html' });
      res.end(html);
    });
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({ server, url: `http://127.0.0.1:${port}/` });
    });
  });
}

function startClient() {
  const proc = spawn(EXE, [], { stdio: ['pipe', 'pipe', 'pipe'] });
  let buf = '';
  const pending = new Map();
  proc.stdout.on('data', (d) => {
    buf += d.toString();
    let idx;
    while ((idx = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, idx);
      buf = buf.slice(idx + 1);
      if (!line.trim()) continue;
      let msg;
      try { msg = JSON.parse(line); } catch { continue; }
      if (msg.id !== undefined && pending.has(msg.id)) {
        pending.get(msg.id)(msg);
        pending.delete(msg.id);
      }
    }
  });
  proc.stderr.on('data', (d) => { if (process.env.SPECTRA_TEST_VERBOSE) process.stderr.write(`[server] ${d}`); });

  let nextId = 1;
  function send(method, params) {
    const id = nextId++;
    return new Promise((resolve) => {
      pending.set(id, resolve);
      proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });
  }
  async function callTool(name, args) {
    const res = await send('tools/call', { name, arguments: { project: PROJECT, ...args } });
    if (res.error) return { __error: res.error };
    const text = res.result?.content?.[0]?.text;
    try { return JSON.parse(text); } catch { return text; }
  }
  async function init() {
    await send('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'spectra-smoke', version: '0.0.1' } });
    proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
    await sleep(150);
  }
  return { proc, init, callTool };
}

// Cible une ligne de snapshot par rôle (button/textbox/...) — évite de
// matcher la StaticText d'un <label> qui partage le même texte que le champ
// qu'il décrit (ex: "Email " apparaît à la fois sur le <label> et le
// <input>, et le <label> précède toujours l'input dans l'ordre du document).
function refForRole(snapshotText, role, label) {
  const line = snapshotText.split('\n').find((l) => l.includes(role) && l.includes(`"${label}"`));
  return line ? line.match(/\[(e\d+)\]/)?.[1] : null;
}

function refFor(snapshotText, label) {
  const line = snapshotText.split('\n').find((l) => l.includes(`"${label}"`));
  return line ? line.match(/\[(e\d+)\]/)?.[1] : null;
}

function setupRecipeProject() {
  const dir = mkdtempSync(path.join(tmpdir(), 'spectra-smoke-recipe-'));
  mkdirSync(path.join(dir, '.spectra', 'recipes'), { recursive: true });
  writeFileSync(
    path.join(dir, '.spectra', 'recipes', 'ping.mjs'),
    "export default async function ping(ctx, args) { return { ok: true, echoed: args }; }\n"
  );
  return dir;
}

async function main() {
  if (!existsSync(EXE)) {
    console.log(`Binaire absent (${EXE}) — build release en cours (peut prendre ~1-2 min)...`);
    execSync('cargo build --release --package spectra-server', { cwd: REPO_ROOT, stdio: 'inherit' });
  }

  const { server, url: PAGE_URL } = await serveFixture();
  const recipeProject = setupRecipeProject();
  const client = startClient();
  await client.init();

  // Reprend un snapshot detail=full frais et retourne son texte brut — à
  // rappeler avant CHAQUE ref, jamais réutiliser une ref d'un appel précédent.
  async function freshSnapshotText() {
    const snap = await client.callTool('browser_snapshot', { detail: 'full' });
    return snap.text || JSON.stringify(snap);
  }

  console.log('\n=== launch / navigate ===');
  const launch = await client.callTool('browser_launch', { headless: true });
  assert(launch.status === 'ok', 'browser_launch');

  const nav = await client.callTool('browser_navigate', { url: PAGE_URL });
  assert(!nav.__error, 'browser_navigate');

  console.log('\n=== snapshot ===');
  let text = await freshSnapshotText();
  assert(text.includes('RootWebArea'), 'browser_snapshot detail=full contient la racine');

  const refsOnly = await client.callTool('browser_snapshot', { detail: 'refs_only' });
  assert(!refsOnly.__error, 'browser_snapshot detail=refs_only');

  console.log('\n=== interactions ===');
  let emailRef = refForRole(text, 'textbox', 'Email ');
  const typeResult = emailRef ? await client.callTool('browser_type', { ref: emailRef, text: 'test@example.com' }) : { __error: 'ref introuvable' };
  assert(emailRef && !typeResult.__error, 'browser_type');

  text = await freshSnapshotText();
  const countryRef = text.split('\n').find((l) => l.includes('combobox'))?.match(/\[(e\d+)\]/)?.[1];
  const selResult = countryRef ? await client.callTool('browser_select_option', { ref: countryRef, value: 'fr' }) : { __error: 'ref introuvable' };
  assert(countryRef && !selResult.__error, 'browser_select_option');

  text = await freshSnapshotText();
  const submitRef = refFor(text, 'Submit');
  if (submitRef) {
    await client.callTool('browser_click', { ref: submitRef });
    const formResult = await client.callTool('browser_evaluate', { expression: "document.getElementById('formResult').textContent" });
    assert((formResult.value_json || '').startsWith('submitted:test@example.com'), `browser_click (submit) — formResult=${JSON.stringify(formResult.value_json)}`);
  } else {
    assert(false, 'browser_click submit — ref introuvable');
  }

  text = await freshSnapshotText();
  const clickMeRef = refFor(text, 'Click me');
  if (clickMeRef) {
    const clickResult = await client.callTool('browser_click', { ref: clickMeRef, diff_only: true });
    assert(!clickResult.__error, 'browser_click diff_only=true');
  } else {
    assert(false, 'browser_click diff_only=true — ref introuvable');
  }

  text = await freshSnapshotText();
  const hoverRef = refFor(text, 'hover-here');
  if (hoverRef) {
    await client.callTool('browser_hover', { ref: hoverRef });
    const hoverResult = await client.callTool('browser_evaluate', { expression: "document.getElementById('hoverTarget').textContent" });
    assert(hoverResult.value_json === 'hovered', `browser_hover — texte=${JSON.stringify(hoverResult.value_json)}`);
  } else {
    assert(false, 'browser_hover — ref introuvable');
  }

  text = await freshSnapshotText();
  const emailRef2 = text.split('\n').find((l) => l.includes('textbox') && l.toLowerCase().includes('email'))?.match(/\[(e\d+)\]/)?.[1];
  const fillResult = await client.callTool('browser_fill_form', {
    fields: emailRef2 ? [{ ref: emailRef2, value: 'other@example.com' }] : [],
  });
  assert(emailRef2 && !fillResult.__error, 'browser_fill_form');

  console.log('\n=== screenshot / wait_for ===');
  const shot = await client.callTool('browser_screenshot', {});
  assert(typeof shot.image_base64 === 'string' && shot.image_base64.length > 100, 'browser_screenshot retourne une image');

  const waited = await client.callTool('browser_wait_for', { text: 'clicked', timeout_ms: 2000 });
  assert(waited.satisfied === true, 'browser_wait_for(text="clicked")');

  console.log('\n=== dialog (alert) ===');
  text = await freshSnapshotText();
  const alertRef = refFor(text, 'Trigger alert');
  if (alertRef) {
    const t0 = Date.now();
    const alertClick = await client.callTool('browser_click', { ref: alertRef });
    assert(!alertClick.__error, 'browser_click(alertRef) réussit');
    assert(Date.now() - t0 < 3000, 'alert() auto-accepté sans bloquer');
  } else {
    assert(false, 'dialog alert — ref introuvable');
  }

  console.log('\n=== console / network ===');
  const consoleMsgs = await client.callTool('browser_console_messages', {});
  const hasClickLog = (consoleMsgs.messages || []).some((m) => (m.text || '').includes('click event fired'));
  assert(hasClickLog, 'browser_console_messages capture le console.log du click');

  text = await freshSnapshotText();
  const fetchRef = refFor(text, 'Fetch');
  if (fetchRef) {
    await client.callTool('browser_click', { ref: fetchRef });
    await sleep(300);
  }
  const netReqs = await client.callTool('browser_network_requests', {});
  assert(!netReqs.__error && Array.isArray(netReqs.groups), 'browser_network_requests retourne des groupes par domaine');
  const localGroup = (netReqs.groups || []).find((g) => (g.domain || '').startsWith('127.0.0.1'));
  assert(!!localGroup, 'browser_network_requests contient un groupe pour notre serveur local');

  let requestId = localGroup?.ids?.[0];
  if (requestId) {
    const detail = await client.callTool('browser_network_request_detail', { request_id: requestId });
    assert(!detail.__error, 'browser_network_request_detail');
  } else {
    assert(false, 'browser_network_request_detail — aucun request_id trouvé dans le groupe local');
  }

  console.log('\n=== evaluate / performance ===');
  const evalResult = await client.callTool('browser_evaluate', { expression: '1 + 1' });
  assert(evalResult.value_json === 2, 'browser_evaluate');

  const perf = await client.callTool('browser_performance_metrics', {});
  assert(!perf.__error && ('fcp_ms' in perf || 'ttfb_ms' in perf), 'browser_performance_metrics');

  console.log('\n=== tabs ===');
  const tabNew = await client.callTool('browser_tabs', { action: 'new', url: 'about:blank' });
  assert(tabNew.opened, 'browser_tabs action=new');
  const tabList = await client.callTool('browser_tabs', { action: 'list' });
  assert((tabList.pages || []).length >= 2, 'browser_tabs action=list voit les 2 onglets');
  if (tabNew.opened) {
    const tabClose = await client.callTool('browser_tabs', { action: 'close', page_id: tabNew.opened });
    assert(!tabClose.__error, 'browser_tabs action=close');
  }

  console.log('\n=== file upload ===');
  text = await freshSnapshotText();
  const fileInputRef = text.split('\n').find((l) => l.toLowerCase().includes('choose file'))?.match(/\[(e\d+)\]/)?.[1];
  if (fileInputRef) {
    const upload = await client.callTool('browser_file_upload', { ref: fileInputRef, paths: [UPLOAD_FIXTURE] });
    assert(!upload.__error, 'browser_file_upload');
    const fileResult = await client.callTool('browser_evaluate', { expression: "document.getElementById('fileResult').textContent" });
    assert(fileResult.value_json === 'upload-sample.txt', `fichier bien reçu par la page — obtenu ${JSON.stringify(fileResult.value_json)}`);
  } else {
    assert(false, 'browser_file_upload — ref introuvable');
  }

  console.log('\n=== recipe ===');
  const recipeResult = await client.callTool('browser_run_recipe', { project: recipeProject, recipe: 'ping', args: { hello: 'world' } });
  assert(recipeResult.ok === true && recipeResult.echoed?.hello === 'world', `browser_run_recipe — obtenu ${JSON.stringify(recipeResult)}`);

  console.log('\n=== storage state ===');
  await client.callTool('browser_evaluate', { expression: "localStorage.setItem('smoke','1')" });
  const exported = await client.callTool('browser_storage_state', { action: 'export' });
  assert(exported?.origins?.[0]?.local_storage?.smoke === '1', 'browser_storage_state action=export');
  const imported = await client.callTool('browser_storage_state', { action: 'import', state: exported });
  assert(imported.web_storage_applied === true, 'browser_storage_state action=import');

  console.log('\n=== drag ===');
  text = await freshSnapshotText();
  const item1Ref = refFor(text, 'One');
  const item3Ref = refFor(text, 'Three');
  if (item1Ref && item3Ref) {
    const drag = await client.callTool('browser_drag', { from_ref: item1Ref, to_ref: item3Ref });
    assert(!drag.__error, 'browser_drag');
    const dropResult = await client.callTool('browser_evaluate', { expression: "document.getElementById('dropResult').textContent" });
    assert((dropResult.value_json || '').startsWith('dropped item-1 onto item-3'), `drag détecté côté page — obtenu ${JSON.stringify(dropResult.value_json)}`);
  } else {
    assert(false, 'browser_drag — refs introuvables');
  }

  console.log('\n=== act_sequence ===');
  text = await freshSnapshotText();
  const countryRef2 = text.split('\n').find((l) => l.includes('combobox'))?.match(/\[(e\d+)\]/)?.[1];
  const seq = await client.callTool('browser_act_sequence', {
    actions: countryRef2 ? [{ op: 'select_option', ref: countryRef2, value: 'be', label: 'switch-country' }] : [],
  });
  assert(seq.status === 'ok', `browser_act_sequence — obtenu ${JSON.stringify(seq.status)}`);

  console.log('\n=== report / sessions ===');
  const report = await client.callTool('browser_report', {});
  assert(report.summary && report.summary.navigations >= 1, 'browser_report');
  assert((report.summary?.dialogs || 0) >= 1, 'browser_report compte le dialog alert() de ce test');

  const sessions = await client.callTool('browser_sessions', { action: 'list' });
  assert((sessions.active_sessions || []).some((s) => s.project === PROJECT), 'browser_sessions action=list');

  console.log('\n=== cleanup (arrêt propre, pas de hard-kill) ===');
  const closeAll = await client.callTool('browser_sessions', { action: 'close_all' });
  assert(!closeAll.__error, 'browser_sessions action=close_all');

  client.proc.stdin.end();
  await sleep(300);
  server.close();

  console.log(`\n${failures === 0 ? 'TOUS LES TESTS PASSENT' : `${failures} ÉCHEC(S)`}`);
  process.exit(failures === 0 ? 0 : 1);
}

main().catch((e) => {
  console.error('FATAL', e);
  process.exit(1);
});
