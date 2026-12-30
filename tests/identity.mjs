// Identité signée (Web Bot Auth) et murs anti-bot, de bout en bout : vrai Chrome, serveur local qui VÉRIFIE les
// signatures avec le Web Crypto de Node (aucun code partagé avec l'implémentation Rust).
// Usage : node tests/identity.mjs   (SPECTRA_EXE pour cibler un binaire)
import { execFile, spawnSync } from 'node:child_process';
import { promisify } from 'node:util';
import { createPublicKey, verify } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { assert, checkExe, EXE, failureCount, serve, startClient } from './lib/mcp.mjs';

checkExe();
const dir = mkdtempSync(path.join(tmpdir(), 'spectra-identity-'));
const AGENT = 'https://bot.example.test';
const keyEnv = { SPECTRA_BOT_AUTH_KEY: path.join(dir, 'k.pem'), SPECTRA_BOT_AUTH_AGENT: AGENT };
const cli = (args, env = {}) => spawnSync(EXE, ['identity', ...args], { env: { ...process.env, ...keyEnv, ...env }, encoding: 'utf8' });

console.log('=== ligne de commande ===');
assert(cli(['show']).status === 1, 'show sans clé : erreur claire');
assert(cli(['init']).status === 0, 'init crée la clé');
assert(cli(['init']).status === 1, 'init ne remplace jamais une clé existante');
const directory = JSON.parse(cli(['directory']).stdout);
const jwk = JSON.parse(directory.body).keys[0];
assert(directory.url === `${AGENT}/.well-known/http-message-signatures-directory` && jwk.kty === 'OKP' && !('d' in jwk), 'annuaire : clé publique seulement', directory);
const pub = createPublicKey({ key: jwk, format: 'jwk' });

/** Refait la base de signature de la RFC 9421 à partir de ce que le serveur a REÇU, puis vérifie. */
function check(headers, authority) {
  const input = headers['signature-input'], sig = headers.signature?.match(/^sig1=:(.+):$/)?.[1];
  if (!input || !sig) return { ok: false, why: 'absent' };
  const params = input.slice('sig1='.length);
  const components = [...params.match(/^\(([^)]*)\)/)[1].matchAll(/"([^"]+)"(;[a-z]+(?:="[^"]*")?)?/g)];
  const lines = components.map(([full, name]) => {
    if (name === '@authority') return `${full}: ${authority}`;
    const raw = headers[name];
    return `${full}: ${full.includes(';key=') ? raw.slice(raw.indexOf('=') + 1) : raw}`;
  });
  const base = [...lines, `"@signature-params": ${params}`].join('\n');
  const num = (k) => Number(params.match(new RegExp(`;${k}=(\\d+)`))[1]);
  const now = Date.now() / 1000;
  return { ok: verify(null, Buffer.from(base), pub, Buffer.from(sig, 'base64')), fresh: num('created') <= now + 1 && num('expires') > now && num('expires') - num('created') <= 60, nonce: params.match(/nonce="([^"]+)"/)[1], tag: params.includes('tag="web-bot-auth"') };
}
{
  const p = directory.headers['Signature-Input'].slice(5);
  const base = `"@authority";req: bot.example.test\n"@signature-params": ${p}`;
  assert(verify(null, Buffer.from(base), pub, Buffer.from(directory.headers.Signature.slice(6, -1), 'base64')), 'annuaire : réponse signée par la clé publiée');
}

const seen = [];
const other = await serve((req, res) => { seen.push({ at: 'other', url: req.url, h: req.headers }); res.writeHead(200, { 'Content-Type': 'text/html' }); res.end('<title>Arrivée</title><p>' + 'contenu réel '.repeat(30)); });
const WALLS = {
  '/cf': [403, { 'cf-mitigated': 'challenge' }, '<title>Just a moment...</title><p>Checking'],
  '/aws': [405, { 'x-amzn-waf-action': 'captcha' }, '<title>Human Verification</title>'],
  '/slow': [429, { 'Retry-After': '30' }, 'doucement'],
};
const app = await serve((req, res) => {
  let body = ''; req.on('data', (d) => (body += d)); req.on('end', () => {
    seen.push({ at: 'app', url: req.url, h: req.headers, method: req.method, body });
    if (WALLS[req.url]) { const [s, h, b] = WALLS[req.url]; res.writeHead(s, { 'Content-Type': 'text/html', ...h }); return res.end(b); }
    if (req.url === '/hop') { res.writeHead(302, { Location: `http://127.0.0.1:${other.port}/arrivee` }); return res.end(); }
    res.writeHead(200, { 'Content-Type': 'text/html', 'Set-Cookie': 'panier=42; Path=/' });
    res.end(`<title>Accueil</title><p>${'vraie page '.repeat(30)}</p><iframe src="http://127.0.0.1:${other.port}/pub"></iframe><img src="/img.png">
      <form method="post" action="/envoi"><input name="nom" aria-label="Nom" value="Zoé & co"><button>Envoyer</button></form>`);
  });
});
const allow = { SPECTRA_ALLOW_HOSTS: `127.0.0.1:${app.port},127.0.0.1:${other.port}` };
const last = (at, url) => seen.findLast((r) => r.at === at && r.url === url);
const A = `127.0.0.1:${app.port}`, B = `127.0.0.1:${other.port}`;

async function run(label, env, fn) {
  console.log(`\n=== ${label} ===`);
  const c = startClient({ project: `spectra-identity-${label}`, env: { ...allow, ...env } });
  await c.init();
  await c.callTool('browser_launch', { headless: true });
  try { await fn(c); } finally { await c.callTool('browser_sessions', { action: 'close_all' }); c.close(); }
}

let plain;
await run('sans identité', { SPECTRA_BOT_AUTH_AGENT: '' }, async (c) => {
  await c.callTool('browser_navigate', { url: `${app.url}/` });
  await c.callTool('browser_navigate', { url: `${app.url}/deux` });
  plain = last('app', '/deux').h;
  assert(!plain['signature-agent'] && !plain.signature, 'rien n\'est signé par défaut');
});

await run('format cloudflare', keyEnv, async (c) => {
  const nav = await c.callTool('browser_navigate', { url: `${app.url}/` });
  const first = check(last('app', '/').h, A);
  assert(first.ok && first.fresh && first.tag, 'navigation signée, signature valide et courte', first);
  assert(last('app', '/').h['signature-agent'] === `"${AGENT}"`, 'Signature-Agent en chaîne');
  assert(!String(nav).includes('🧱'), 'page normale : aucun mur annoncé');
  assert(!last('other', '/pub').h.signature, 'une iframe tierce ne reçoit PAS l\'identité');
  assert(!last('app', '/img.png').h.signature, 'une image non plus');
  await c.callTool('browser_navigate', { url: `${app.url}/deux` });
  const h = last('app', '/deux').h;
  assert(check(h, A).nonce !== first.nonce, 'nonce différent à chaque requête');
  const strip = (x) => Object.keys(x).filter((k) => !k.startsWith('signature')).sort().join();
  assert(strip(h) === strip(plain) && h.cookie === 'panier=42' && h['user-agent'] === plain['user-agent'], 'les autres en-têtes et les cookies sont intacts', { signed: strip(h), plain: strip(plain) });
  await c.callTool('browser_navigate', { url: `${app.url}/hop` });
  assert(check(last('app', '/hop').h, A).ok && check(last('other', '/arrivee').h, B).ok, 'redirection : chaque saut est signé pour SON hôte');
  assert(!check(last('other', '/arrivee').h, A).ok, 'une signature ne se rejoue pas sur un autre hôte');
  await c.callTool('browser_navigate', { url: `${app.url}/` });
  await c.callTool('browser_evaluate', { expression: 'document.forms[0].submit()' });
  await c.callTool('browser_wait_for', { text: 'vraie page', timeout_ms: 3000 });
  const post = last('app', '/envoi');
  assert(post?.method === 'POST' && new URLSearchParams(post.body).get('nom') === 'Zoé & co' && check(post.h, A).ok, 'formulaire POST : corps intact et signé', post);
});

await run('format ietf, hôtes choisis', { ...keyEnv, SPECTRA_BOT_AUTH_FORMAT: 'ietf', SPECTRA_BOT_AUTH_HOSTS: '127.0.0.1' }, async (c) => {
  await c.callTool('browser_navigate', { url: `${app.url}/` });
  const h = last('app', '/').h;
  assert(h['signature-agent'] === `sig1="${AGENT}"` && check(h, A).ok, 'Signature-Agent en dictionnaire, signature valide', h['signature-agent']);
});

await run('murs anti-bot', { SPECTRA_BOT_AUTH_AGENT: '' }, async (c) => {
  for (const [url, words] of [['/cf', ['Cloudflare', 'HTTP 403']], ['/aws', ['AWS WAF', 'ne la résous pas']], ['/slow', ['trop de requêtes', '30 s']]]) {
    const out = String(await c.callTool('browser_navigate', { url: app.url + url }));
    assert(out.startsWith('🧱') && words.every((w) => out.includes(w)), `mur nommé : ${url}`, out.slice(0, 200));
  }
  const back = String(await c.callTool('browser_navigate', { url: `${app.url}/` }));
  assert(!back.includes('🧱'), 'la page suivante n\'hérite pas du mur');
});
// asynchrone : le serveur local vit dans CE process, un appel bloquant l'empêcherait de répondre
const cap = JSON.parse((await promisify(execFile)(EXE, ['capture', `${app.url}/cf`, '--timeout', '15'], { env: { ...process.env, ...allow } })).stdout);
assert(cap.wall?.vendor === 'Cloudflare' && cap.wall.kind === 'challenge', 'capture : champ wall de spectra.render/1', cap.wall);

rmSync(dir, { recursive: true, force: true }); // créé plus haut par ce test
app.server.close(); other.server.close();
console.log(`\n${failureCount() === 0 ? 'OK' : 'ÉCHECS : ' + failureCount()}`);
process.exit(failureCount() === 0 ? 0 : 1);
