// Banc de mesure : coût en jetons (≈ caractères / 3,5) et justesse des nouveaux
// outils, contre un VRAI binaire (stdio JSON-RPC), sans toucher au Spectra en service.
//
// Usage : node tests/bench.mjs [chemin\spectra-server.exe]
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const EXE = process.argv[2] || path.join(here, '..', 'target', 'release', 'spectra-server.exe');
const tok = (s) => Math.round(String(s).length / 3.5);
let fails = 0;
const ok = (c, l) => { console.log(`${c ? 'PASS' : 'FAIL'} — ${l}`); if (!c) fails++; };

const env = { ...process.env, SPECTRA_PREWARM: '0', SPECTRA_FOCUS: '0' };
const proc = spawn(EXE, [], { stdio: ['pipe', 'pipe', 'inherit'], env });
let buf = '';
const waiting = new Map();
proc.stdout.on('data', (d) => {
  buf += d.toString();
  let i;
  while ((i = buf.indexOf('\n')) >= 0) {
    const line = buf.slice(0, i).trim();
    buf = buf.slice(i + 1);
    if (!line) continue;
    try {
      const m = JSON.parse(line);
      if (m.id != null && waiting.has(m.id)) { waiting.get(m.id)(m); waiting.delete(m.id); }
    } catch {}
  }
});
let nextId = 1;
function rpc(method, params) {
  const id = nextId++;
  proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  return new Promise((res, rej) => {
    waiting.set(id, res);
    setTimeout(() => rej(new Error('timeout ' + method)), 90000);
  });
}
async function call(name, args = {}) {
  const r = await rpc('tools/call', { name, arguments: { project: 'spectra-bench', ...args } });
  if (r.error) throw new Error(JSON.stringify(r.error));
  const parts = r.result.content || [];
  const text = parts.filter((p) => p.type === 'text').map((p) => p.text).join('\n');
  const images = parts.filter((p) => p.type === 'image');
  return { text, images, isError: !!r.result.isError };
}

const html = readFileSync(path.join(here, 'fixtures', 'qcm.html'), 'utf8');
const srv = { close() {} };
// URL data: (aucun réseau local requis)
const local = 'data:text/html;charset=utf-8,' + encodeURIComponent(html);

try {
  await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'bench', version: '1' } });
  proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');

  const tools = await rpc('tools/list', {});
  const schema = JSON.stringify(tools.result.tools);
  console.log(`outils: ${tools.result.tools.length} · schémas ≈ ${tok(schema)} jetons (${schema.length} car.)`);

  // ── 1. Formulaire / QCM par libellés ──
  let r = await call('browser_navigate', { url: local });
  console.log(`\n[navigate qcm] ≈ ${tok(r.text)} jetons\n${r.text}\n`);
  ok(/Quiz d'essai/.test(r.text), 'titre de la page');
  ok(/radio Paris/.test(r.text), 'radios visibles avec refs');

  r = await call('browser_fill_form', {
    fields: [
      { ref: 'Prénom', value: 'Mathis' },
      { ref: 'Email', value: 'mathis@example.org' },
      { ref: 'Niveau', value: 'Expert' },
      { ref: 'Capitale de la France > Paris', value: 'oui' },
      { ref: 'La Terre est ronde > Oui', value: 'oui' },
      { ref: "J'accepte les conditions", value: 'oui' },
    ],
  });
  console.log(`[fill_form] ≈ ${tok(r.text)} jetons\n${r.text}\n`);
  ok(/^ok 6 champs/.test(r.text), 'six champs remplis par libellé');

  r = await call('browser_fill_form', { fields: [{ ref: 'Oui', value: 'oui' }] });
  ok(/ambigu/.test(r.text), 'libellé ambigu refusé avec explication');

  r = await call('browser_find', { query: 'bouton valider' });
  const m = r.text.match(/\[(e\d+) button Valider\]/);
  ok(!!m, 'find « bouton valider » → ' + (m ? m[1] : r.text));
  r = await call('browser_click', { ref: m[1] });
  console.log(`[click valider] ≈ ${tok(r.text)} jetons\n${r.text}\n`);
  ok(/"prenom":"Mathis"/.test(r.text) && /"niveau":"exp"/.test(r.text) && /"q1":"paris"/.test(r.text) && /"q2":"oui"/.test(r.text) && /"cgu":"on"/.test(r.text), 'le formulaire reçu contient les bonnes réponses (diff)');

  // refs stables : l'ancienne ref du bouton marche encore
  r = await call('browser_click', { ref: m[1] });
  ok(!/ERR/.test(r.text), 'ref stable après une action');

  // ── 2. Page lourde ──
  r = await call('browser_navigate', { url: 'https://fr.wikipedia.org/wiki/Rust_(langage)' });
  console.log(`[navigate wikipédia] ${r.text.length} car. ≈ ${tok(r.text)} jetons (avant : ~40 000 car. / 13 000 jetons)`);
  console.log(r.text.split('\n').slice(0, 25).join('\n') + '\n…');
  ok(tok(r.text) < 2600, 'Wikipédia sous 2 600 jetons');
  r = await call('browser_find', { query: 'lien Mozilla' });
  console.log(`\n[find lien Mozilla] ≈ ${tok(r.text)} jetons\n${r.text}`);
  ok(/Mozilla/.test(r.text), 'find atteint un lien noyé dans la prose');
  r = await call('browser_read', {});
  console.log(`\n[read défaut] ≈ ${tok(r.text)} jetons\n${r.text.slice(0, 400)}…`);
  ok(/langage de programmation/.test(r.text), 'read renvoie le texte principal');

  r = await call('browser_screenshot', {});
  const img = r.images[0];
  ok(!!img && img.mimeType === 'image/jpeg', 'capture en image JPEG');
  console.log(`[screenshot] base64 ${img ? img.data.length : 0} car. · ${r.text}`);
} catch (e) {
  console.log('ERREUR', e.message);
  fails++;
} finally {
  try { await call('browser_sessions', { action: 'close_all' }); } catch {}
  srv.close();
  proc.kill();
  console.log(fails ? `\n${fails} échec(s)` : '\ntout est bon');
  process.exit(fails ? 1 : 0);
}
