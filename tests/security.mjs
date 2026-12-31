// Tests de sécurité de Spectra (bout en bout, vrai Chrome sans fenêtre) :
//  - réseau : refus par défaut des réseaux internes, schémas exotiques, redirections, iframes ; dérogation par configuration ;
//  - dialogues JavaScript jamais acceptés d'office ;
//  - noms de recettes assainis ; piles console structurées.
// Usage : node tests/security.mjs   (SPECTRA_EXE pour cibler un binaire)
import { mkdtempSync, mkdirSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { assert, checkExe, failureCount, serve, sleep, startClient } from './lib/mcp.mjs';

checkExe();

const hits = { secret: 0, other: 0, cadre: 0 };

const secret = await serve((req, res) => {
  hits.secret++;
  res.writeHead(200, { 'Content-Type': 'text/html' });
  res.end('<title>SECRET</title><h1>secret interne</h1>');
});

const PAGE = `<!doctype html><title>Page</title><body>
<button id="del" onclick="document.getElementById('r').textContent='confirm='+confirm('Supprimer ?')">Supprimer</button>
<button id="ask" onclick="document.getElementById('r').textContent='prompt='+prompt('Nom ?','def')">Demander</button>
<button id="al" onclick="alert('Info');document.getElementById('r').textContent='alert-fermee'">Alerter</button>
<button id="boom" onclick="boom()">Boom</button>
<button id="rej" onclick="Promise.reject(new Error('rejet-non-gere'))">Rejet</button>
<p id="r">rien</p>
<script>
function boom(){ throw new Error('explosion-test'); }
</script>`;

const app = await serve((req, res) => {
  if (req.url.startsWith('/redir')) {
    res.writeHead(302, { Location: `http://127.0.0.1:${secret.port}/interne` });
    res.end();
    return;
  }
  if (req.url.startsWith('/hote')) {
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end(`<title>Hôte</title><p>hôte</p><iframe src="${req.url.includes('tiers') ? `http://localhost:${app.port}` : ''}/cadre"></iframe>`);
    return;
  }
  if (req.url.startsWith('/cadre')) {
    hits.cadre++;
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end(`<iframe src="http://127.0.0.1:${secret.port}/imbrique"></iframe><script>setTimeout(()=>{location.href='http://127.0.0.1:${secret.port}/redirige'},200)</script>`);
    return;
  }
  if (req.url.startsWith('/iframe')) {
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end(`<title>Cadre</title><iframe src="http://127.0.0.1:${secret.port}/dans-iframe"></iframe><p>page avec cadre</p>`);
    return;
  }
  res.writeHead(200, { 'Content-Type': 'text/html' });
  res.end(PAGE);
});

// Seul le serveur « app » est autorisé : le serveur « secret » (même machine, autre port) doit rester refusé.
const client = startClient({
  project: 'spectra-security',
  env: { SPECTRA_ALLOW_HOSTS: `127.0.0.1:${app.port},localhost:${app.port}`, SPECTRA_DIALOG_TIMEOUT_S: '8', SPECTRA_NET_POLICY: '', SPECTRA_BASE_URL: '' },
});
await client.init();
await client.callTool('browser_launch', { headless: true });

console.log('\n=== réseau : refus par défaut ===');
const refus = [
  `http://127.0.0.1:${secret.port}/`,
  'http://localhost:1/',
  'http://169.254.169.254/latest/meta-data/',
  'http://10.0.0.1/',
  'http://172.16.0.1/',
  'http://192.168.0.1/',
  'http://[::1]:80/',
  'http://[fd00::1]/',
  'http://2130706433/',
  'http://0x7f.0.0.1/',
  'http://[::ffff:127.0.0.1]/',
  'file:///C:/Windows/win.ini',
  'data:text/html,<h1>x</h1>',
  'javascript:alert(1)',
  'chrome://version',
  'ftp://example.com/',
];
for (const u of refus) {
  const r = await client.callTool('browser_navigate', { url: u });
  assert(typeof r === 'string' && r.startsWith('ERR navigation refusée'), `navigate refusé : ${u}`, r?.slice?.(0, 120));
}
const tabNew = await client.callTool('browser_tabs', { action: 'new', url: 'http://169.254.169.254/' });
assert(typeof tabNew === 'string' && tabNew.includes('refusée'), 'browser_tabs new refuse une URL interne', tabNew);
assert(hits.secret === 0, 'le serveur interne n\'a reçu aucune requête', hits);

console.log('\n=== réseau : dérogation par configuration ===');
const ok = await client.callTool('browser_navigate', { url: `${app.url}/` });
assert(typeof ok === 'string' && !ok.startsWith('ERR') && ok.includes('Supprimer'), 'le serveur déclaré dans SPECTRA_ALLOW_HOSTS reste permis', String(ok).slice(0, 150));

console.log('\n=== réseau : redirection vers une adresse interne ===');
const redir = await client.callTool('browser_navigate', { url: `${app.url}/redir` });
assert(hits.secret === 0, 'redirection vers le serveur interne : aucune requête reçue', hits);
assert(typeof redir === 'string' && (redir.includes('bloqué') || redir.includes('ERR') || !redir.includes('secret interne')), 'redirection signalée ou page vide', String(redir).slice(0, 200));

console.log('\n=== réseau : iframe vers une adresse interne ===');
await client.callTool('browser_navigate', { url: `${app.url}/iframe` });
await sleep(600);
assert(hits.secret === 0, 'iframe vers le serveur interne : aucune requête reçue', hits);

console.log('\n=== réseau : cadre d\'un autre site, isolé dans son propre processus ===');
for (const other of [false, true]) {
  await client.callTool('browser_navigate', { url: `${app.url}/hote${other ? '-tiers' : ''}` });
  await sleep(900);
  assert(hits.cadre > (other ? 1 : 0), `le cadre ${other ? "d'un autre site" : 'du même site'} est bien chargé`, hits);
  assert(hits.secret === 0, '… sa redirection et ses propres cadres n\'atteignent pas le serveur interne', hits);
}

console.log('\n=== dialogues JavaScript ===');
await client.callTool('browser_navigate', { url: `${app.url}/` });
let snap = await client.callTool('browser_find', { query: 'bouton Supprimer' });
let ref = String(snap).match(/\[(e\d+)/)?.[1];
const clicked = await client.callTool('browser_click', { ref });
assert(typeof clicked === 'string' && clicked.includes('dialogue JavaScript en attente') && clicked.includes('confirm'), 'un confirm reste en attente et est remonté à l\'agent', String(clicked).slice(0, 200));
const st = await client.callTool('browser_dialog', { action: 'status' });
assert(st?.pending?.kind === 'confirm' && st.pending.message === 'Supprimer ?', 'browser_dialog status décrit la question', st);
const blocked = await client.callTool('browser_evaluate', { expression: 'document.title' });
assert(typeof blocked === 'string' && blocked.includes('dialogue JavaScript en attente'), 'tant qu\'une question est en attente, les outils le disent au lieu de rester accrochés', blocked);
const dis = await client.callTool('browser_dialog', { action: 'dismiss' });
assert(dis?.resolved?.resolution === 'dismissed', 'dismiss explicite', dis);
let r = await client.callTool('browser_evaluate', { expression: 'document.getElementById("r").textContent' });
assert(String(r).includes('confirm=false'), 'la page a reçu « Annuler » (jamais accepté d\'office)', r);

// prompt accepté avec texte
snap = await client.callTool('browser_find', { query: 'bouton Demander' });
ref = String(snap).match(/\[(e\d+)/)?.[1];
await client.callTool('browser_click', { ref });
const acc = await client.callTool('browser_dialog', { action: 'accept', text: 'Alice' });
assert(acc?.resolved?.resolution === 'accepted', 'accept explicite d\'un prompt', acc);
r = await client.callTool('browser_evaluate', { expression: 'document.getElementById("r").textContent' });
assert(String(r).includes('prompt=Alice'), 'le prompt a reçu le texte choisi par l\'agent', r);

// alert : fermé aussitôt, journalisé
snap = await client.callTool('browser_find', { query: 'bouton Alerter' });
ref = String(snap).match(/\[(e\d+)/)?.[1];
await client.callTool('browser_click', { ref });
await sleep(400);
r = await client.callTool('browser_evaluate', { expression: 'document.getElementById("r").textContent' });
assert(String(r).includes('alert-fermee'), 'un alert est fermé sans bloquer la page', r);
const hist = await client.callTool('browser_dialog', { action: 'status' });
assert(hist?.history?.some((h) => h.kind === 'alert' && h.resolution === 'accepted_auto'), 'l\'alert est journalisé', hist);

// refus automatique après délai (8 s) : jamais d'acceptation
snap = await client.callTool('browser_find', { query: 'bouton Supprimer' });
ref = String(snap).match(/\[(e\d+)/)?.[1];
await client.callTool('browser_click', { ref });
await sleep(9500);
const h2 = await client.callTool('browser_dialog', { action: 'status' });
assert(!h2?.pending && h2?.history?.some((h) => h.kind === 'confirm' && h.resolution === 'dismissed_timeout'), 'sans réponse, la question est refusée (dismissed_timeout)', h2);
r = await client.callTool('browser_evaluate', { expression: 'document.getElementById("r").textContent' });
assert(String(r).includes('confirm=false'), 'la page a reçu « Annuler » après le délai', r);

console.log('\n=== console : piles structurées ===');
snap = await client.callTool('browser_find', { query: 'bouton Boom' });
ref = String(snap).match(/\[(e\d+)/)?.[1];
await client.callTool('browser_click', { ref });
snap = await client.callTool('browser_find', { query: 'bouton Rejet' });
ref = String(snap).match(/\[(e\d+)/)?.[1];
await client.callTool('browser_click', { ref });
await sleep(400);
const cons = await client.callTool('browser_console_messages', { level: 'error' });
assert(cons?.schema === 'spectra.console/1' && Array.isArray(cons.messages), 'schéma spectra.console/1', cons);
const ex = cons?.messages?.find((m) => m.text.includes('explosion-test'));
assert(ex && ex.kind === 'exception', 'exception non attrapée remontée (kind=exception)', ex);
assert(ex?.stack?.[0]?.function === 'boom' && ex.stack[0].line > 0 && ex.stack[0].column > 0 && ex.stack[0].url.startsWith(app.url), 'pile structurée : fonction, url, ligne, colonne (base 1)', ex?.stack);
assert(typeof ex?.location === 'string' && ex.location.startsWith(app.url), 'location url:ligne:colonne', ex?.location);
const rej = cons?.messages?.find((m) => m.text.includes('rejet-non-gere'));
assert(rej && rej.kind === 'unhandledrejection', 'promesse rejetée non gérée (kind=unhandledrejection)', rej);

console.log('\n=== noms de recettes ===');
const proj = mkdtempSync(path.join(tmpdir(), 'spectra-sec-'));
mkdirSync(path.join(proj, '.spectra', 'recipes'), { recursive: true });
writeFileSync(path.join(proj, '.spectra', 'recipes', 'ok.mjs'), 'export default async function(){ return {ok:true}; }\n');
writeFileSync(path.join(proj, '.spectra', 'evil.mjs'), 'export default async function(){ return {pwned:true}; }\n');
for (const bad of ['../evil', '..\\evil', 'a/../../evil', '/etc/passwd', 'C:/x', '..', '.evil', 'a\nb']) {
  const rr = await client.callTool('browser_run_recipe', { project: proj, recipe: bad });
  assert(typeof rr === 'string' && rr.startsWith('ERR') && !JSON.stringify(rr).includes('pwned'), `recette refusée : ${JSON.stringify(bad)}`, String(rr).slice(0, 140));
}
const good = await client.callTool('browser_run_recipe', { project: proj, recipe: 'ok' });
assert(good && (good.ok === true || good?.result?.ok === true || JSON.stringify(good).includes('true')), 'une recette valide s\'exécute encore', good);
const del = await client.callTool('browser_recipe', { project: proj, action: 'delete', name: '../evil' });
assert(existsSync(path.join(proj, '.spectra', 'evil.mjs')), 'delete ../evil ne sort pas du dossier des recettes', del);

console.log(`\n${failureCount() === 0 ? 'OK' : 'ÉCHECS : ' + failureCount()}`);
client.close();
secret.server.close();
app.server.close();
process.exit(failureCount() === 0 ? 0 : 1);
