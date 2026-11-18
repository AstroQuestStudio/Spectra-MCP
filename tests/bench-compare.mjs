// Comparatif ancien ↔ nouveau Spectra, sur les MÊMES scénarios, contre de vrais binaires.
// Usage : node tests/bench-compare.mjs <ancien.exe> <nouveau.exe> [sortie.json]
//
// Mesures : jetons ≈ caractères / 3,5 (texte) ; une image coûte ≈ largeur×hauteur / 750 jetons ;
// un base64 envoyé comme texte coûte ≈ caractères / 3.
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const [OLD, NEW, OUT] = process.argv.slice(2);
if (!OLD || !NEW) { console.error('usage: bench-compare.mjs ancien.exe nouveau.exe [out.json]'); process.exit(2); }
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
      if (!line) continue;
      try { const m = JSON.parse(line); if (m.id != null && waiting.has(m.id)) { waiting.get(m.id)(m); waiting.delete(m.id); } } catch {}
    }
  });
  let id = 1;
  const rpc = (method, params) => new Promise((res, rej) => {
    const i = id++;
    waiting.set(i, res);
    proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: i, method, params }) + '\n');
    setTimeout(() => rej(new Error('timeout ' + method)), 90000);
  });
  const stats = { calls: 0, chars: 0, imageTokens: 0, ms: 0 };
  async function call(name, args = {}) {
    const t0 = Date.now();
    const r = await rpc('tools/call', { name, arguments: { project, ...args } });
    const dt = Date.now() - t0;
    if (r.error) throw new Error(name + ': ' + JSON.stringify(r.error));
    const parts = r.result.content || [];
    const text = parts.filter((p) => p.type === 'text').map((p) => p.text).join('\n');
    const imgs = parts.filter((p) => p.type === 'image');
    stats.calls++; stats.chars += text.length; stats.ms += dt;
    return { text, imgs, ms: dt, chars: text.length };
  }
  return {
    call, stats, proc, rpc,
    async init() {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'bench', version: '1' } });
      proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
      const t = await rpc('tools/list', {});
      return t.result.tools;
    },
    async close() { try { await call('browser_sessions', { action: 'close_all' }); } catch {} proc.kill(); },
  };
}

// ancien format : [e12] role "nom" — nouveau format : [e12 role nom]
function refOf(text, role, name) {
  const esc = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const a = text.match(new RegExp(`\\[(e\\d+)\\] ${role} \\\\?"[^"\\n]*${esc}`));
  if (a) return a[1];
  const b = text.match(new RegExp(`\\[(e\\d+) ${role} [^\\]\\n]*${esc}`));
  return b ? b[1] : null;
}
const unwrap = (t) => { try { const j = JSON.parse(t); return j.text ?? t; } catch { return t; } };

const html = readFileSync(path.join(here, 'fixtures', 'qcm.html'), 'utf8');
const srv = { close() {} };
// URL data: (aucun réseau local requis)
const local = 'data:text/html;charset=utf-8,' + encodeURIComponent(html);

async function run(label, exe, isNew) {
  const c = client(exe, 'spectra-bench-' + label);
  const R = { label };
  try {
    const tools = await c.init();
    const schema = JSON.stringify(tools);
    R.tools = tools.length; R.schemaChars = schema.length; R.schemaTokens = tok(schema.length);

    // 1. Page lourde
    let r = await c.call('browser_navigate', { url: 'https://fr.wikipedia.org/wiki/Rust_(langage)' });
    const body = unwrap(r.text);
    R.wikiChars = r.chars; R.wikiTokens = tok(r.chars); R.wikiMs = r.ms;
    R.wikiRefs = (body.match(/\[e\d+[\] ]/g) || []).length || (r.text.match(/\[e\d+\]/g) || []).length;

    // 2. Formulaire / QCM
    c.stats.calls = 0; c.stats.chars = 0; c.stats.ms = 0;
    r = await c.call('browser_navigate', { url: local });
    let qtext = r.text;
    const t0 = Date.now();
    if (isNew) {
      await c.call('browser_fill_form', { fields: [
        { ref: 'Prénom', value: 'Mathis' }, { ref: 'Email', value: 'mathis@example.org' },
        { ref: 'Niveau', value: 'Expert' }, { ref: 'Capitale de la France > Paris', value: 'oui' },
        { ref: 'La Terre est ronde > Oui', value: 'oui' }, { ref: "J'accepte les conditions", value: 'oui' } ] });
      const f = await c.call('browser_find', { query: 'bouton valider' });
      await c.call('browser_click', { ref: refOf(f.text, 'button', 'Valider') });
    } else {
      // ancien : une action par champ, refs à reprendre après chaque action
      const step = async (fn) => { const s = await c.call('browser_snapshot', {}); return fn(unwrap(s.text)); };
      await step((s) => c.call('browser_type', { ref: refOf(s, 'textbox', 'Prénom'), text: 'Mathis' }));
      await step((s) => c.call('browser_type', { ref: refOf(s, 'textbox', 'Email'), text: 'mathis@example.org' }));
      await step((s) => c.call('browser_select_option', { ref: refOf(s, 'combobox', 'Niveau'), value: 'exp' }));
      await step((s) => c.call('browser_click', { ref: refOf(s, 'radio', 'Paris') }));
      await step((s) => c.call('browser_click', { ref: refOf(s, 'radio', 'Oui') }));
      await step((s) => c.call('browser_click', { ref: refOf(s, 'checkbox', "J'accepte") }));
      await step((s) => c.call('browser_click', { ref: refOf(s, 'button', 'Valider') }));
    }
    R.qcmCalls = c.stats.calls; R.qcmChars = c.stats.chars; R.qcmTokens = tok(c.stats.chars); R.qcmMs = Date.now() - t0;
    const ev = await c.call('browser_evaluate', { expression: "document.getElementById('resultat').textContent" });
    R.qcmResult = ev.text.slice(0, 200);
    R.qcmCorrect = /"prenom":"Mathis"/.test(ev.text) && /"q1":"paris"/.test(ev.text) && /"cgu":"on"/.test(ev.text);

    // 3. Capture d'écran
    r = await c.call('browser_screenshot', {});
    if (isNew) {
      const im = r.imgs[0];
      const dims = (r.text.match(/(\d+)x(\d+)/) || [0, 1024, 576]);
      R.shotChars = im ? im.data.length : 0;
      R.shotTokens = Math.round((dims[1] * dims[2]) / 750);
      R.shotKind = 'image JPEG ' + dims[1] + 'x' + dims[2];
    } else {
      R.shotChars = r.chars;
      R.shotTokens = Math.round(r.chars / 3);
      R.shotKind = 'base64 PNG dans le texte';
    }
  } catch (e) { R.error = e.message; }
  await c.close();
  return R;
}

const oldR = await run('ancien', OLD, false);
const newR = await run('nouveau', NEW, true);
srv.close();
const res = { date: new Date().toISOString(), ancien: oldR, nouveau: newR };
if (OUT) writeFileSync(OUT, JSON.stringify(res, null, 2));
console.log(JSON.stringify(res, null, 2));
process.exit(0);
