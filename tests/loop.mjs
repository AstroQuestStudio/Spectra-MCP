// Boucle voir -> localiser -> corriger -> prouver : HMR réel (faux serveur Vite en WebSocket), dossier de preuves,
// rendu JavaScript (outil MCP et ligne de commande `capture`).
// Usage : node tests/loop.mjs
import { createHash } from 'node:crypto';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { assert, checkExe, EXE, failureCount, serve, sleep, startClient } from './lib/mcp.mjs';

checkExe();

// ── faux serveur de développement : page + WebSocket « vite-hmr » ─────────────────────────────
const sockets = [];
function frame(text) {
  const p = Buffer.from(text);
  const head = p.length < 126 ? Buffer.from([0x81, p.length]) : Buffer.from([0x81, 126, p.length >> 8, p.length & 255]);
  return Buffer.concat([head, p]);
}
const dev = await serve((req, res) => {
  if (req.url.startsWith('/api/items')) {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ items: ['a', 'b'] }));
    return;
  }
  if (req.url.startsWith('/api/boom')) {
    res.writeHead(500, { 'Content-Type': 'application/json' });
    res.end('{"error":"boom"}');
    return;
  }
  if (req.url.startsWith('/spa')) {
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    res.end(`<!doctype html><title>SPA</title><div id="root"></div><script>
      fetch('/api/items').then(r=>r.json()).then(d=>{document.getElementById('root').innerHTML='<h1>Rendu JS</h1><ul>'+d.items.map(i=>'<li>'+i+'</li>').join('')+'</ul>'});
    </script><noscript>JavaScript requis</noscript>`);
    return;
  }
  res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
  res.end(`<!doctype html><title>Dev</title><body><h1 id="t">Version 1</h1>
<button onclick="fetch('/api/boom');null.f()">Casser</button><button onclick="document.getElementById('t').textContent='Après clic'">Valider</button>
<script>const ws=new WebSocket('ws://'+location.host+'/','vite-hmr');ws.onmessage=e=>{const m=JSON.parse(e.data);if(m.type==='update')document.getElementById('t').textContent='Version 2';};</script>`);
});
dev.server.on('upgrade', (req, socket) => {
  const accept = createHash('sha1').update(req.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\nSec-WebSocket-Protocol: vite-hmr\r\n\r\n`);
  socket.write(frame('{"type":"connected"}'));
  sockets.push(socket);
  socket.on('error', () => {});
});
const pushHmr = (m) => sockets.forEach((s) => { try { s.write(frame(JSON.stringify(m))); } catch {} });

const project = mkdtempSync(path.join(tmpdir(), 'spectra-loop-'));
mkdirSync(path.join(project, '.spectra', 'recipes'), { recursive: true });
const env = { SPECTRA_ALLOW_HOSTS: `127.0.0.1:${dev.port}`, SPECTRA_BASE_URL: '' };
const c = startClient({ project, env });
await c.init();
await c.callTool('browser_launch', { headless: true });
await c.callTool('browser_navigate', { url: `${dev.url}/` });
await sleep(400);

console.log('\n=== HMR ===');
let t0 = Date.now();
const none = await c.callTool('browser_hmr', { timeout_ms: 400 });
assert(none?.schema === 'spectra.hmr/1' && none.result === 'timeout', 'page avec HMR mais sans événement : timeout', none);
pushHmr({ type: 'update', updates: [{ type: 'js-update', path: '/src/App.tsx', acceptedPath: '/src/App.tsx', timestamp: 1 }] });
await sleep(150); // la trame arrive AVANT l'appel de l'outil (édition puis appel)
const upd = await c.callTool('browser_hmr', { timeout_ms: 3000 });
assert(upd?.result === 'update' && upd.events?.[0]?.paths?.[0] === '/src/App.tsx', 'trame arrivée avant l\'appel : update + modules touchés', upd);
assert(String(await c.callTool('browser_evaluate', { expression: 'document.getElementById("t").textContent' })).includes('Version 2'), 'la page a bien appliqué la mise à jour');
const again = await c.callTool('browser_hmr', { timeout_ms: 300 });
assert(again?.result === 'timeout', 'une trame n\'est rendue qu\'une fois (consommée)', again);
setTimeout(() => pushHmr({ type: 'error', err: { message: 'Unexpected token (12:3)', id: '/src/Bad.tsx', loc: { file: '/src/Bad.tsx', line: 12, column: 3 } } }), 250);
const err = await c.callTool('browser_hmr', { timeout_ms: 4000 });
assert(err?.result === 'error' && err.events?.[0]?.location === '/src/Bad.tsx:12:3', 'erreur de compilation : result=error + fichier:ligne:colonne', err);
setTimeout(() => pushHmr({ type: 'full-reload', path: '*' }), 250);
const fr = await c.callTool('browser_hmr', { timeout_ms: 4000 });
assert(fr?.result === 'full-reload', 'rechargement complet annoncé pendant l\'attente', fr);

console.log('\n=== preuves ===');
const recipePass = { name: 'valider', start_url: `${dev.url}/`, steps: [{ op: 'click', t: { role: 'button', name: 'Valider' } }, { op: 'expect', v: 'Après clic' }], checks: { console_errors: true } };
const recipeFail = { name: 'casser', start_url: `${dev.url}/`, steps: [{ op: 'click', t: { role: 'button', name: 'Casser' } }, { op: 'wait', v: 'ceci-napparait-jamais' }], checks: { console_errors: true } };
writeFileSync(path.join(project, '.spectra', 'recipes', 'valider.json'), JSON.stringify(recipePass));
writeFileSync(path.join(project, '.spectra', 'recipes', 'casser.json'), JSON.stringify(recipeFail));
const ok = await c.callTool('browser_prove', { name: 'valider', label: 'ok-1' });
assert(ok?.result === 'pass' && ok.schema === 'spectra.proof/1', 'preuve pass', ok);
const proofOk = JSON.parse(readFileSync(ok.report, 'utf8'));
assert(proofOk.steps.length === 3 && proofOk.steps.every((s) => s.ok), 'une ligne par étape (départ + 2)', proofOk.steps);
assert(proofOk.steps.every((s) => s.after && existsSync(path.join(ok.dir, s.after)) && s.before && existsSync(path.join(ok.dir, s.before))), 'captures avant/après existantes pour chaque étape');
assert(proofOk.steps[1].before === proofOk.steps[0].after, 'l\'« avant » d\'une étape est l\'« après » de la précédente');
const bad = await c.callTool('browser_prove', { name: 'casser', label: 'ko-1' });
assert(bad?.result === 'fail' && bad.failure?.includes('ceci-napparait-jamais'), 'preuve fail : cause lisible', bad);
const proofKo = JSON.parse(readFileSync(bad.report, 'utf8'));
assert(proofKo.failed_step === 2, 'failed_step = index de l\'étape en échec (0 = départ, 1 = clic, 2 = attente)', proofKo.failed_step);
const ce = proofKo.console_errors?.find((e) => e.text.includes('null'));
assert(ce && ce.kind === 'exception' && ce.stack?.[0]?.url?.startsWith(dev.url) && ce.stack[0].line > 0, 'erreurs console du parcours avec pile structurée', proofKo.console_errors);
assert(proofKo.failed_requests?.some((r) => r.url.includes('/api/boom') && r.status === 500), 'requête en échec relevée (500)', proofKo.failed_requests);
const badLabel = await c.callTool('browser_prove', { name: 'valider', label: '../hors' });
assert(typeof badLabel === 'string' && badLabel.startsWith('ERR'), 'étiquette de preuve refusée si c\'est un chemin', badLabel);

console.log('\n=== rendu JavaScript ===');
const r = await c.callTool('browser_render', { url: `${dev.url}/spa`, json_responses: true });
assert(r?.schema === 'spectra.render/1' && r.status === 200 && r.title === 'SPA', 'rendu : statut et titre', r);
const full = JSON.parse(readFileSync(r.file, 'utf8'));
assert(full.html.includes('<h1>Rendu JS</h1>') && full.html.includes('<li>b</li>'), 'le HTML final contient le DOM construit par JavaScript');
assert(full.text.includes('Rendu JS') && !full.text.includes('JavaScript requis'), 'texte visible rendu');
assert(full.responses?.some((x) => x.url.endsWith('/api/items') && x.body.includes('"items"')), 'corps JSON des fetch/XHR joint', full.responses);
const refused = await c.callTool('browser_render', { url: 'http://169.254.169.254/latest/' });
assert(typeof refused === 'string' && refused.includes('refusé'), 'rendu : réseau interne refusé', refused);
const tabsAfter = String(await c.callTool('browser_tabs', { action: 'list' }));
assert(!tabsAfter.includes('/spa'), 'l\'onglet de rendu est fermé ensuite', tabsAfter);

console.log('\n=== ligne de commande : spectra-server capture ===');
// asynchrone : le serveur de test vit dans CE process, il ne doit pas être bloqué pendant l'appel
const run = promisify(execFile);
const spawnAsync = (args) => run(EXE, args, { env: { ...process.env, ...env }, encoding: 'utf8', timeout: 90000, maxBuffer: 64 * 1024 * 1024 }).then((r) => ({ status: 0, stdout: r.stdout, stderr: r.stderr })).catch((e) => ({ status: e.code, stdout: e.stdout ?? '', stderr: e.stderr ?? '' }));
const cli = await spawnAsync(['capture', `${dev.url}/spa`, '--json-responses', '--timeout', '30']);
let cliJson = null;
try { cliJson = JSON.parse(cli.stdout); } catch {}
assert(cli.status === 0 && cliJson?.schema === 'spectra.render/1' && cliJson.html.includes('Rendu JS'), 'capture : code 0 et JSON spectra.render/1', { status: cli.status, err: cli.stderr?.slice(0, 200), out: cli.stdout?.slice(0, 200) });
const cliBad = await spawnAsync(['capture', 'http://169.254.169.254/']);
let badJson = null;
try { badJson = JSON.parse(cliBad.stdout); } catch {}
assert(cliBad.status === 3 && badJson?.refused === true, 'capture : réseau interne = code 3 et refused:true', { status: cliBad.status, out: cliBad.stdout?.slice(0, 200) });

console.log(`\n${failureCount() === 0 ? 'OK' : 'ÉCHECS : ' + failureCount()}`);
await c.callTool('browser_sessions', { action: 'close_all' }, { withProject: false });
c.close();
dev.server.close();
sockets.forEach((s) => s.destroy());
process.exit(failureCount() === 0 ? 0 : 1);
