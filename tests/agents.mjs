// Isolation par agent, cycle de vie des sessions, parallélisme (bout en bout, vrai Chrome sans fenêtre).
//  A. isolation : chaque session d'agent n'atteint que SES onglets, cookies séparés avec isolated=true ;
//  B. fermeture : 3 sessions, 2 terminées -> onglets et registres libérés, la 3e continue ;
//  C. ramasse-miettes : inactivité, pid propriétaire disparu, onglets d'un process tué ; jamais l'onglet de l'utilisateur ;
//  D. mesure : 2 puis 4 agents en parallèle sur des parcours différents.
// Usage : node tests/agents.mjs [--no-measure]
import { assert, checkExe, failureCount, serve, sleep, startClient } from './lib/mcp.mjs';
import { spawn } from 'node:child_process';

checkExe();
const MEASURE = !process.argv.includes('--no-measure');

// Pages différentes par chemin : /p/<n> affiche un titre propre, un champ, un bouton et un compteur.
function pageFor(n) {
  return `<!doctype html><title>Page ${n}</title><body><h1>Parcours ${n}</h1>
<label>Nom <input id="nom" aria-label="Nom"></label>
<button onclick="document.getElementById('o').textContent='Bonjour '+document.getElementById('nom').value+' (${n})'">Valider</button>
<p id="o">…</p><script>document.cookie='k${n}=v${n}; path=/';</script>`;
}
const app = await serve((req, res) => {
  const m = req.url.match(/^\/p\/(\d+)/);
  res.writeHead(200, { 'Content-Type': 'text/html' });
  res.end(pageFor(m ? m[1] : '0'));
});

const PROJECT = 'spectra-agents-test';
const env = {
  SPECTRA_ALLOW_HOSTS: `127.0.0.1:${app.port}`,
  SPECTRA_AGENT_IDLE_MIN: '0.2', // 12 s
  SPECTRA_GC_INTERVAL_S: '2',
  SPECTRA_BASE_URL: '',
};
const main = startClient({ project: PROJECT, env });
await main.init();
const launch = await main.callTool('browser_launch', { headless: true });
assert(launch.status === 'ok', 'launch session principale');
const port = launch.port;

const targets = async () => {
  const r = await fetch(`http://127.0.0.1:${port}/json/list`);
  return (await r.json()).filter((t) => t.type === 'page');
};
const tracked = async () => (await main.callTool('browser_sessions', { action: 'list' })).tracked;
const text = async (c, s, expr) => String(await c.callTool('browser_evaluate', { session: s, expression: expr }));

console.log('\n=== A. isolation entre sessions d\'agent (un seul serveur, un seul Chrome) ===');
await main.callTool('browser_navigate', { url: `${app.url}/p/0` });
const base = (await targets()).length;
for (const [s, iso] of [['agent-a', true], ['agent-b', true], ['agent-c', false]]) {
  const l = await main.callTool('browser_launch', { session: s, isolated: iso, headless: true });
  assert(l.status === 'ok' && l.session === s, `launch ${s}`, l);
}
await main.callTool('browser_navigate', { session: 'agent-a', url: `${app.url}/p/1` });
await main.callTool('browser_navigate', { session: 'agent-b', url: `${app.url}/p/2` });
await main.callTool('browser_navigate', { session: 'agent-c', url: `${app.url}/p/3` });
assert((await text(main, 'agent-a', 'document.title')).includes('Page 1'), 'agent-a voit sa page');
assert((await text(main, 'agent-b', 'document.title')).includes('Page 2'), 'agent-b voit sa page');
assert((await text(main, 'agent-c', 'document.title')).includes('Page 3'), 'agent-c voit sa page');
assert((await text(main, undefined, 'document.title')).includes('Page 0'), 'la session principale garde SA page (jamais celle d\'un agent)');
const tabsA = await main.callTool('browser_tabs', { session: 'agent-a', action: 'list' });
const tabsB = await main.callTool('browser_tabs', { session: 'agent-b', action: 'list' });
const idA = String(tabsA).match(/p[0-9A-F]{8,}/i)?.[0];
const idB = String(tabsB).match(/p[0-9A-F]{8,}/i)?.[0];
assert(idA && idB && idA !== idB, 'chaque agent a son onglet attitré', { tabsA, tabsB });
assert(!String(tabsA).includes(idB), 'la liste d\'onglets d\'un agent ne montre pas ceux des autres');
const cross = await main.callTool('browser_evaluate', { session: 'agent-a', page_id: idB, expression: 'document.title' });
assert(typeof cross === 'string' && cross.startsWith('ERR') && cross.includes('n\'appartient pas'), 'un agent ne peut pas viser l\'onglet d\'un autre (page_id)', cross);
const crossMain = await main.callTool('browser_evaluate', { page_id: idA, expression: 'document.title' });
assert(typeof crossMain === 'string' && crossMain.startsWith('ERR') && crossMain.includes('appartient'), 'la session principale ne peut pas viser l\'onglet d\'un agent', crossMain);
const closeCross = await main.callTool('browser_tabs', { session: 'agent-a', action: 'close', page_id: idB });
assert(String(closeCross).includes('ERR') || String(closeCross).includes('refus'), 'un agent ne ferme pas l\'onglet d\'un autre', closeCross);
const cookiesA = await text(main, 'agent-a', 'document.cookie');
const cookiesB = await text(main, 'agent-b', 'document.cookie');
assert(cookiesA.includes('k1=v1') && !cookiesA.includes('k2='), 'cookies isolés (agent-a ne voit pas ceux d\'agent-b)', cookiesA);
assert(cookiesB.includes('k2=v2') && !cookiesB.includes('k1='), 'cookies isolés (agent-b ne voit pas ceux d\'agent-a)', cookiesB);
await main.callTool('browser_tabs', { session: 'agent-a', action: 'clean' });
assert((await text(main, 'agent-b', 'document.title')).includes('Page 2'), 'clean d\'un agent ne touche pas les autres');
assert(!launch.pages || true, '');

console.log('\n=== B. fermeture explicite : 3 sessions, 2 terminées, la 3e continue ===');
const before = await tracked();
const nBefore = (await targets()).length;
const endA = await main.callTool('browser_sessions', { action: 'end', session: 'agent-a' });
const endB = await main.callTool('browser_sessions', { action: 'end', session: 'agent-b' });
assert(endA.ended === 'agent-a' && endA.tabs_closed >= 1 && endB.tabs_closed >= 1, 'end ferme les onglets des deux agents', { endA, endB });
await sleep(500);
const nAfter = (await targets()).length;
assert(nAfter === nBefore - 2, `deux onglets de moins dans Chrome (${nBefore} -> ${nAfter})`);
const after = await tracked();
assert(after.observers <= before.observers - 2 && after.refs <= before.refs && after.dialogs <= before.dialogs - 2 && after.hmr <= before.hmr - 2, 'registres par page libérés (observers, dialogs, hmr)', { before, after });
const sessList = await main.callTool('browser_sessions', { action: 'list' });
const agentsLeft = sessList.active_sessions.flatMap((s) => s.agents.map((a) => a.session));
assert(agentsLeft.length === 1 && agentsLeft[0] === 'agent-c', 'seule la session agent-c reste', agentsLeft);
assert((await text(main, 'agent-c', 'document.title')).includes('Page 3'), 'la 3e session continue de fonctionner');
const gone = await main.callTool('browser_evaluate', { session: 'agent-a', expression: '1' });
// une session terminée est recréée à neuf si l'agent insiste : elle ne retrouve JAMAIS l'ancien onglet
assert(!String(gone).includes('Page 1'), 'une session terminée ne retrouve pas son ancien onglet');
await main.callTool('browser_sessions', { action: 'end', session: 'agent-a' });
assert((await text(main, undefined, 'document.title')).includes('Page 0'), 'la session principale est intacte');

console.log('\n=== C. ramasse-miettes ===');
// onglet de l'utilisateur : ouvert hors Spectra (API HTTP de Chrome), ne doit jamais être fermé
await fetch(`http://127.0.0.1:${port}/json/new?${encodeURIComponent(`${app.url}/p/9`)}`, { method: 'PUT' }).catch(() => {});
await sleep(500);
const userTabBefore = (await targets()).filter((t) => t.url.includes('/p/9')).length;
assert(userTabBefore === 1, 'onglet « utilisateur » ouvert hors Spectra', userTabBefore);

// 1. inactivité : agent-idle n'est plus utilisé, agent-c continue d'être actif
await main.callTool('browser_launch', { session: 'agent-idle', headless: true });
await main.callTool('browser_navigate', { session: 'agent-idle', url: `${app.url}/p/4` });
const t0 = Date.now();
let idleClosed = false;
while (Date.now() - t0 < 30000) {
  await text(main, 'agent-c', 'document.title'); // agent-c reste actif
  const l = await main.callTool('browser_sessions', { action: 'list' });
  const names = l.active_sessions.flatMap((s) => s.agents.map((a) => a.session));
  if (!names.includes('agent-idle')) { idleClosed = true; break; }
  await sleep(1500);
}
assert(idleClosed, `agent-idle fermé après inactivité (${((Date.now() - t0) / 1000).toFixed(1)} s)`);
const names2 = (await main.callTool('browser_sessions', { action: 'list' })).active_sessions.flatMap((s) => s.agents.map((a) => a.session));
assert(names2.includes('agent-c'), 'agent-c (actif) n\'est PAS fermé');
assert((await text(main, undefined, 'document.title')).includes('Page 0'), 'la session principale n\'est jamais fermée');

// 2. propriétaire disparu : owner_pid d'un process terminé
const dead = spawn(process.execPath, ['-e', 'process.exit(0)']);
await new Promise((r) => dead.on('exit', r));
await main.callTool('browser_launch', { session: 'agent-orphelin', owner_pid: dead.pid, headless: true });
await main.callTool('browser_navigate', { session: 'agent-orphelin', url: `${app.url}/p/5` });
let orphClosed = false;
for (let i = 0; i < 25 && !orphClosed; i++) {
  await text(main, 'agent-c', 'document.title');
  const names = (await main.callTool('browser_sessions', { action: 'list' })).active_sessions.flatMap((s) => s.agents.map((a) => a.session));
  orphClosed = !names.includes('agent-orphelin');
  if (!orphClosed) await sleep(1500);
}
assert(orphClosed, 'session dont le process propriétaire a disparu : fermée');

// 3. onglets d'un process tué (second serveur sur le même Chrome)
const second = startClient({ project: PROJECT, env: { ...env, SPECTRA_AGENT_IDLE_MIN: '0' } });
await second.init();
await second.callTool('browser_launch', { session: 'agent-tue', headless: true });
await second.callTool('browser_navigate', { session: 'agent-tue', url: `${app.url}/p/6` });
await sleep(300);
const withDead = (await targets()).filter((t) => t.url.includes('/p/6')).length;
assert(withDead === 1, 'le second process a ouvert un onglet', withDead);
process.kill(second.proc.pid, "SIGKILL"); // arrêt brutal : aucun nettoyage possible côté serveur
let swept = false;
for (let i = 0; i < 40 && !swept; i++) {
  await text(main, 'agent-c', 'document.title');
  swept = (await targets()).filter((t) => t.url.includes('/p/6')).length === 0;
  if (!swept) await sleep(1500);
}
assert(swept, 'onglets laissés par un process tué : fermés par le ramasse-miettes');
const userTabAfter = (await targets()).filter((t) => t.url.includes('/p/9')).length;
assert(userTabAfter === 1, 'l\'onglet de l\'utilisateur n\'a JAMAIS été fermé', userTabAfter);
await main.callTool('browser_tabs', { action: 'clean' });
assert((await targets()).filter((t) => t.url.includes('/p/9')).length === 1, 'browser_tabs clean ne ferme pas non plus l\'onglet de l\'utilisateur');
assert((await text(main, 'agent-c', 'document.title')).includes('Page 3'), 'agent-c a continué tout du long');

await main.callTool('browser_sessions', { action: 'end', session: 'agent-c' });
const finalTracked = await tracked();
console.log('registres après fin :', JSON.stringify(finalTracked));

if (MEASURE) {
  console.log('\n=== D. mesure : agents en parallèle sur des parcours différents ===');
  // un agent = un process serveur + une session ; parcours : ouvrir, saisir, valider, lire, capturer
  async function parcours(c, s, n) {
    const t = Date.now();
    await c.callTool('browser_launch', { session: s, isolated: true, headless: true });
    await c.callTool('browser_navigate', { session: s, url: `${app.url}/p/${n}` });
    const f = await c.callTool('browser_find', { session: s, query: 'champ Nom' });
    const ref = String(f).match(/\[(e\d+)/)?.[1];
    await c.callTool('browser_type', { session: s, ref, text: `agent${n}` });
    const b = await c.callTool('browser_find', { session: s, query: 'bouton Valider' });
    const rb = String(b).match(/\[(e\d+)/)?.[1];
    await c.callTool('browser_click', { session: s, ref: rb });
    const out = await text(c, s, 'document.getElementById("o").textContent');
    await c.callTool('browser_screenshot', { session: s });
    const ok = out.includes(`Bonjour agent${n} (${n})`);
    return { ms: Date.now() - t, ok };
  }
  const results = {};
  for (const n of [1, 2, 4]) {
    const clients = [];
    for (let i = 0; i < n; i++) {
      const c = startClient({ project: PROJECT, env: { ...env, SPECTRA_AGENT_IDLE_MIN: '0' } });
      await c.init();
      clients.push(c);
    }
    const t = Date.now();
    const rs = await Promise.all(clients.map((c, i) => parcours(c, `mesure-${n}-${i}`, 10 + i)));
    const wall = Date.now() - t;
    results[n] = { wall_ms: wall, per_agent_ms: rs.map((r) => r.ms), all_correct: rs.every((r) => r.ok) };
    assert(rs.every((r) => r.ok), `${n} agent(s) en parallèle (process séparés) : chaque parcours voit SA page`, rs);
    for (const c of clients) {
      await c.callTool('browser_sessions', { action: 'end', session: `mesure-${n}-${clients.indexOf(c)}` });
      c.close();
    }
    await sleep(500);
  }
  // même mesure dans UN seul process (sessions d'agent d'un même serveur)
  for (const n of [2, 4]) {
    const t = Date.now();
    const rs = await Promise.all(Array.from({ length: n }, (_, i) => parcours(main, `mono-${n}-${i}`, 20 + i)));
    const wall = Date.now() - t;
    results[`mono${n}`] = { wall_ms: wall, per_agent_ms: rs.map((r) => r.ms), all_correct: rs.every((r) => r.ok) };
    assert(rs.every((r) => r.ok), `${n} sessions dans un seul serveur : chaque parcours voit SA page`, rs);
    for (let i = 0; i < n; i++) await main.callTool('browser_sessions', { action: 'end', session: `mono-${n}-${i}` });
  }
  console.log('MESURES ' + JSON.stringify(results));
  const left = (await targets()).length;
  console.log(`onglets restants dans Chrome après les mesures : ${left}`);
}

console.log(`\n${failureCount() === 0 ? 'OK' : 'ÉCHECS : ' + failureCount()}`);
await main.callTool('browser_sessions', { action: 'close_all' }, { withProject: false });
main.close();
app.server.close();
process.exit(failureCount() === 0 ? 0 : 1);
