// Banc de bout en bout des nouveautés (budget, audit, source, visuel, recettes, suite,
// onglets par agent) contre un VRAI binaire et un VRAI Chrome.
// Usage : node tests/bench-v2.mjs <spectra-server.exe> [dossier-projet]
import { spawn } from 'node:child_process';
import { mkdirSync, writeFileSync, readFileSync, existsSync, rmSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const EXE = process.argv[2];
const PROJ = path.resolve(process.argv[3] || path.join(process.env.TEMP || '.', 'spectra-v2-proj')).replace(/\\/g, '/');
mkdirSync(path.join(PROJ, '.spectra'), { recursive: true });
writeFileSync(path.join(PROJ, '.spectra', 'config.json'), JSON.stringify({ cortex: 'AstroQuest' }));
if (existsSync(path.join(PROJ, '.spectra', 'recipes'))) rmSync(path.join(PROJ, '.spectra', 'recipes'), { recursive: true, force: true });

const tok = (s) => Math.round(String(s).length / 3.5);
let fails = 0;
const ok = (c, l, extra = '') => { console.log(`${c ? 'PASS' : 'FAIL'} — ${l}${extra ? ' · ' + extra : ''}`); if (!c) fails++; };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function client(label) {
  const proc = spawn(EXE, [], { stdio: ['pipe', 'pipe', 'ignore'], env: { ...process.env, SPECTRA_PREWARM: '0', SPECTRA_FOCUS: '0', SPECTRA_TEST_EMAIL: 'essai@example.org', SPECTRA_TEST_PASSWORD: 'secret-essai' } });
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
  const rpc = (method, params, ms = 120000) => new Promise((res, rej) => {
    const i = id++; waiting.set(i, res);
    proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: i, method, params }) + '\n');
    setTimeout(() => rej(new Error('timeout ' + method)), ms);
  });
  return {
    label,
    async init() {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: label, version: '1' } });
      proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
      return (await rpc('tools/list', {})).result.tools;
    },
    async call(name, args = {}) {
      const r = await rpc('tools/call', { name, arguments: { project: PROJ, ...args } });
      if (r.error) throw new Error(name + ': ' + JSON.stringify(r.error));
      const parts = r.result.content || [];
      return { text: parts.filter((p) => p.type === 'text').map((p) => p.text).join('\n'), images: parts.filter((p) => p.type === 'image'), isError: !!r.result.isError };
    },
    close() { proc.kill(); },
  };
}

const html = readFileSync(path.join(here, 'fixtures', 'qcm.html'), 'utf8');
const QCM = 'data:text/html;charset=utf-8,' + encodeURIComponent(html);
const A = client('agent-A');
let B = null;

try {
  const tools = await A.init();
  const schema = JSON.stringify(tools);
  console.log(`outils: ${tools.length} · schémas ≈ ${tok(schema)} jetons`);
  for (const n of ['browser_budget', 'browser_audit', 'browser_source', 'browser_visual', 'browser_recipe', 'browser_suite', 'browser_find', 'browser_context']) {
    ok(tools.some((t) => t.name === n), `outil ${n} exposé`);
  }

  // ── 0. fenêtre propre : aucune bannière (hauteur de la fenêtre moins celle de la page = barre d'outils seule) ──
  await A.call('browser_navigate', { url: QCM });
  let ch = await A.call('browser_evaluate', { expression: 'window.outerHeight - window.innerHeight' });
  const chrome = parseInt(ch.text.replace(/D/g, ''), 10);
  ok(chrome > 40 && chrome < 125, 'fenêtre : aucune bannière sous la barre d adresse', `${chrome} px de chrome (avec une bannière : ≥ 135)`);

  // ── 1. budget ──
  let r = await A.call('browser_budget', { action: 'set', max_tokens: 4000 });
  ok(/limite 4000/.test(r.text), 'budget : limite posée');
  r = await A.call('browser_navigate', { url: QCM });
  ok(/· budget \d/.test(r.text), 'budget : jauge ajoutée aux réponses', r.text.split('\n').pop());
  r = await A.call('browser_budget', {});
  ok(/browser_navigate/.test(r.text), 'budget : rapport par outil');
  await A.call('browser_budget', { action: 'off' });

  // ── 2. audit ──
  r = await A.call('browser_audit', {});
  console.log(r.text + '\n');
  ok(/a11y \d+\/100/.test(r.text), 'audit : note /100 présente');
  // page volontairement fautive
  const bad = 'data:text/html,' + encodeURIComponent('<html><body><img src="data:image/gif;base64,R0lGODlhAQABAAAAACH5BAEKAAEALAAAAAABAAEAAAICTAEAOw==" width=20 height=20><button></button><input><p style="color:#bbb;background:#fff">Texte pâle</p><h1>A</h1><h3>C</h3></body></html>');
  await A.call('browser_navigate', { url: bad });
  r = await A.call('browser_audit', {});
  console.log(r.text + '\n');
  ok(/lang/.test(r.text) && /sans nom accessible/.test(r.text) && /contraste/.test(r.text) && /alt/.test(r.text), 'audit : détecte lang, noms manquants, contraste, alt');
  ok(/saut de niveau/.test(r.text), 'audit : saut de titre');

  // ── 3. visuel ──
  await A.call('browser_navigate', { url: QCM });
  r = await A.call('browser_visual', { action: 'baseline', name: 'qcm' });
  ok(/^ok référence/.test(r.text), 'visuel : référence enregistrée');
  r = await A.call('browser_visual', { name: 'qcm' });
  ok(/^= identique/.test(r.text) && r.images.length === 0, 'visuel : identique sans image', r.text);
  await A.call('browser_evaluate', { expression: "document.querySelector('button').style.cssText='background:#d00;color:#fff;font-size:30px;padding:30px'; 'ok'" });
  r = await A.call('browser_visual', { name: 'qcm' });
  console.log(r.text);
  ok(/^≠/.test(r.text) && r.images.length === 1, 'visuel : écart détecté + image avant|après', `${r.images[0] ? Math.round(r.images[0].data.length / 1024) + ' Ko base64' : ''}`);

  // ── 4. recettes : enregistrer l'agent, rejouer ──
  await A.call('browser_navigate', { url: QCM });
  r = await A.call('browser_recipe', { action: 'record', name: 'qcm-complet', description: 'remplit et valide le quiz' });
  ok(/^ok enregistrement/.test(r.text), 'recette : enregistrement démarré');
  await A.call('browser_fill_form', { fields: [
    { ref: 'Prénom', value: 'Mathis' }, { ref: 'Email', value: '{{email}}' }, { ref: 'Niveau', value: 'Expert' },
    { ref: 'Capitale de la France > Paris', value: 'oui' }, { ref: 'La Terre est ronde > Oui', value: 'oui' }, { ref: "J'accepte les conditions", value: 'oui' } ] });
  const f = await A.call('browser_find', { query: 'bouton valider' });
  const ref = f.text.match(/\[(e\d+) button Valider\]/)[1];
  await A.call('browser_click', { ref });
  await A.call('browser_recipe', { action: 'expect', text: 'Reçu' });
  r = await A.call('browser_recipe', { action: 'stop' });
  console.log(r.text.split('\n').slice(0, 12).join('\n'));
  ok(/^ok recette enregistrée/.test(r.text) && /saisir/.test(r.text) && /cliquer button « Valider »/.test(r.text), 'recette : étapes lisibles');
  const file = path.join(PROJ, '.spectra', 'recipes', 'qcm-complet.json');
  ok(existsSync(file), 'recette : fichier écrit');
  ok(!readFileSync(file, 'utf8').includes('secret-essai'), 'recette : aucun secret dans le fichier');

  // rejeu sur une page neuve : un seul appel, quasi zéro jeton
  await A.call('browser_navigate', { url: 'data:text/html,<title>vide</title>' });
  r = await A.call('browser_recipe', { action: 'run', name: 'qcm-complet', args: { email: 'rejeu@example.org' } });
  console.log(r.text + `   (≈ ${tok(r.text)} jetons)`);
  ok(/^ok « qcm-complet »/.test(r.text) && tok(r.text) < 60, 'recette : rejeu réussi en un appel, moins de 60 jetons');
  const ev = await A.call('browser_evaluate', { expression: "document.getElementById('resultat').textContent" });
  ok(/rejeu@example.org/.test(ev.text) && /"q1":"paris"/.test(ev.text) && /"q2":"oui"/.test(ev.text), 'recette : la variable {{email}} et les réponses ont bien été rejouées');
  writeFileSync(path.join(PROJ, '.spectra', 'recipes', 'sans-var.json'), JSON.stringify({ name: 'sans-var', start_url: 'https://example.com', steps: [{ op: 'fill', t: { role: 'textbox', name: 'x' }, v: '{{inconnue}}' }] }));
  r = await A.call('browser_recipe', { action: 'run', name: 'sans-var' });
  ok(/variables manquantes : inconnue/.test(r.text), 'recette : variable manquante signalée clairement');

  // page cassée : bouton renommé → réparation (libellé proche) puis échec net
  const rename = (label) => 'data:text/html;charset=utf-8,' + encodeURIComponent(html.replace('>Valider<', `>${label}<`));
  const recipe = JSON.parse(readFileSync(file, 'utf8'));
  recipe.start_url = rename('Valider le quiz');
  writeFileSync(file, JSON.stringify(recipe, null, 2));
  r = await A.call('browser_recipe', { action: 'run', name: 'qcm-complet', args: { email: 'a@b.fr' } });
  console.log(r.text);
  ok(/^ok/.test(r.text) && /réparée/.test(r.text), 'recette : libellé qui a bougé → cible réparée et signalée');
  recipe.start_url = rename('Supprimer');
  writeFileSync(file, JSON.stringify(recipe, null, 2));
  r = await A.call('browser_recipe', { action: 'run', name: 'qcm-complet', args: { email: 'a@b.fr' } });
  console.log(r.text.split('\n').slice(0, 8).join('\n'));
  ok(/^ÉCHEC/.test(r.text) && /étape/.test(r.text), 'recette : bouton disparu → échec net avec l\'étape');

  // ── 5. suite en parallèle, un seul Chrome ──
  recipe.start_url = QCM;
  writeFileSync(file, JSON.stringify(recipe, null, 2));
  const mk = (name, url, expectText) => writeFileSync(path.join(PROJ, '.spectra', 'recipes', name + '.json'), JSON.stringify({ name, start_url: url, steps: [{ op: 'expect', v: expectText }], checks: { console_errors: true, audit: name === 'exemple' } }));
  mk('exemple', 'https://example.com', 'Learn more');
  mk('python', 'https://www.python.org', 'Python');
  mk('mdn', 'https://developer.mozilla.org/fr/docs/Web/JavaScript', 'JavaScript');
  mk('cassee', 'https://example.com', 'Texte qui n existe pas');
  const t0 = Date.now();
  r = await A.call('browser_suite', { names: ['qcm-complet', 'exemple', 'python', 'mdn', 'cassee'], parallel: 3, args: { email: 'suite@example.org' } });
  console.log(r.text + `\n   (${((Date.now() - t0) / 1000).toFixed(1)} s, ≈ ${tok(r.text)} jetons)`);
  ok(/4 ok, 1 échec/.test(r.text) && /✗ ÉCHEC « cassee »/.test(r.text) || /✗.*cassee/.test(r.text), 'suite : 4 ok, 1 échec attendu (« cassee »)');
  ok(/onglets gardés ouverts/.test(r.text), 'suite : l\'onglet en échec reste ouvert');

  // ── 6. deux agents, un seul Chrome, chacun son onglet ──
  await A.call('browser_navigate', { url: 'data:text/html,<title>ONGLET-DE-A</title><h1>A</h1>' });
  B = client('agent-B');
  await B.init();
  await B.call('browser_navigate', { url: 'data:text/html,<title>ONGLET-DE-B</title><h1>B</h1>' });
  const sa = await A.call('browser_snapshot', {});
  const sb = await B.call('browser_snapshot', {});
  ok(/ONGLET-DE-A/.test(sa.text) && /ONGLET-DE-B/.test(sb.text), 'agents : chacun garde son onglet dans le même Chrome', `${sa.text.split('\n')[0].slice(0, 30)} | ${sb.text.split('\n')[0].slice(0, 30)}`);
  const tabs = await A.call('browser_tabs', { action: 'list' });
  console.log(tabs.text);
  const ids = tabs.text.split('\n').filter((l) => /\bp[0-9A-F]{8,}/.test(l));
  ok(ids.length >= 1, 'agents : onglets listés');
} catch (e) {
  console.log('ERREUR', e.message);
  fails++;
} finally {
  try { await A.call('browser_sessions', { action: 'close_all' }); } catch {}
  A.close();
  if (B) B.close();
  console.log(fails ? `\n${fails} échec(s)` : '\ntout est bon');
  process.exit(fails ? 1 : 0);
}
