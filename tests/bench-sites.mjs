// Ancien ↔ nouveau Spectra sur ~20 vrais sites : taille de l'état renvoyé après navigation.
// Usage : node tests/bench-sites.mjs <ancien.exe> <nouveau.exe> [sortie.json]
import { spawn } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const [OLD, NEW, OUT] = process.argv.slice(2);
const SITES = [
  'https://astroquest.fr', 'https://app.astroquest.fr', 'https://fr.wikipedia.org/wiki/Rust_(langage)',
  'https://en.wikipedia.org/wiki/Paris', 'https://news.ycombinator.com', 'https://github.com/rust-lang/rust',
  'https://developer.mozilla.org/fr/docs/Web/JavaScript', 'https://www.rust-lang.org', 'https://docs.rs/tokio',
  'https://www.python.org', 'https://example.com', 'https://www.lemonde.fr', 'https://www.bbc.com/news',
  'https://www.service-public.fr', 'https://www.npmjs.com/package/react', 'https://www.w3.org',
  'https://stackoverflow.com/questions', 'https://www.francetvinfo.fr', 'https://lobste.rs', 'https://www.gouvernement.fr',
];
const tok = (n) => Math.round(n / 3.5);

function client(exe, project) {
  const proc = spawn(exe, [], { stdio: ['pipe', 'pipe', 'ignore'], env: { ...process.env, SPECTRA_PREWARM: '0', SPECTRA_FOCUS: '0' } });
  let buf = '';
  const waiting = new Map();
  proc.stdout.on('data', (d) => {
    buf += d.toString();
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i).trim(); buf = buf.slice(i + 1);
      try { const m = JSON.parse(line); if (m.id != null && waiting.has(m.id)) { waiting.get(m.id)(m); waiting.delete(m.id); } } catch {}
    }
  });
  let id = 1;
  const rpc = (method, params, ms = 60000) => new Promise((res) => {
    const i = id++; waiting.set(i, res);
    proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: i, method, params }) + '\n');
    setTimeout(() => res({ error: 'timeout' }), ms);
  });
  return {
    async init() {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'sites', version: '1' } });
      proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
    },
    async nav(url) {
      const t0 = Date.now();
      const r = await rpc('tools/call', { name: 'browser_navigate', arguments: { project, url } });
      const text = (r.result?.content || []).map((p) => p.text || '').join('\n');
      return { chars: text.length, ms: Date.now() - t0, err: r.error || /^ERR|"error"/.test(text.slice(0, 40)), text };
    },
    async close() { try { await rpc('tools/call', { name: 'browser_sessions', arguments: { action: 'close_all' } }, 8000); } catch {} proc.kill(); },
  };
}

async function runAll(label, exe) {
  const c = client(exe, 'spectra-sites-' + label);
  await c.init();
  const out = {};
  for (const u of SITES) {
    const r = await c.nav(u);
    out[u] = { chars: r.chars, tokens: tok(r.chars), ms: r.ms, err: !!r.err };
    console.log(label.padEnd(8), u.padEnd(52), String(tok(r.chars)).padStart(6), 'jetons', String(r.ms).padStart(6), 'ms', r.err ? 'ERR' : '');
  }
  await c.close();
  return out;
}

const a = await runAll('ancien', OLD);
const n = await runAll('nouveau', NEW);
let sa = 0, sn = 0, k = 0;
const rows = [];
for (const u of SITES) {
  if (a[u].err || n[u].err || !a[u].chars || !n[u].chars) { rows.push({ site: u, ancien: a[u], nouveau: n[u], ignore: true }); continue; }
  sa += a[u].tokens; sn += n[u].tokens; k++;
  rows.push({ site: u, ancien: a[u].tokens, nouveau: n[u].tokens, gain: Math.round(100 - (100 * n[u].tokens) / a[u].tokens) });
}
const res = { date: new Date().toISOString(), sites_comparables: k, total_ancien: sa, total_nouveau: sn, gain_pct: Math.round(100 - (100 * sn) / sa), rows };
if (OUT) writeFileSync(OUT, JSON.stringify(res, null, 2));
console.log(JSON.stringify({ sites: k, ancien: sa, nouveau: sn, gain_pct: res.gain_pct }));
process.exit(0);
