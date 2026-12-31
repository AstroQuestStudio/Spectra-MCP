// Ce que l'agent apprend d'une action : son vrai effet, ses erreurs, les onglets ouverts ; et ce qu'il
// économise (libellés, parcours en un appel, liste d'outils).
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { serve, startClient } from './lib/mcp.mjs';

let passed = 0;
let failed = 0;
const check = (ok, label, detail = '') => {
  ok ? passed++ : failed++;
  console.log(`${ok ? 'PASS' : 'FAIL'} ${label}${ok ? '' : `\n       ${String(detail).slice(0, 700)}`}`);
};
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const filler = 'texte de remplissage '.repeat(12);

const app = await serve(async (req, res) => {
  const u = new URL(req.url, 'http://x');
  const html = (b) => { res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' }); res.end(`<!doctype html><title>${u.pathname}</title>${b}`); };
  const json = (s, o) => { res.writeHead(s, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(o)); };
  if (u.pathname === '/api/lent') { await wait(1200); return json(200, { v: 'RESULTAT' }); }
  if (u.pathname === '/api/echec') return json(422, { erreur: 'adresse déjà prise' });
  if (u.pathname === '/api/attente') { await wait(20000); return json(200, {}); }
  if (u.pathname === '/connexion') return html('<h1>Connexion</h1><input aria-label=Mail>');
  if (u.pathname === '/tardif.js') { await wait(900); res.writeHead(200, { 'Content-Type': 'text/javascript' }); return res.end("document.body.innerHTML='<h1>Monté</h1><button>Entrer</button>'"); }
  if (u.pathname === '/spa') return html('<body>Chargement<script>const s=document.createElement("script");s.src="/tardif.js";document.head.append(s)</script>');
  if (u.pathname === '/parcours') return html(`<p>${filler}</p><div id=z><button onclick="un()">Commencer</button></div><script>
    const apres=(ms,f)=>fetch('/api/lent').then(()=>setTimeout(f,ms));
    function un(){z.textContent='…';apres(200,()=>{z.innerHTML='<label>Prénom<input id=p></label><button onclick="deux()">Continuer</button>'})}
    function deux(){const v=p.value;z.textContent='…';apres(0,()=>{z.textContent='Bienvenue '+v})}</script>`);
  if (u.pathname === '/occupee') return html(`<p>${filler}</p><button onclick="fetch('/api/attente');location.href='http://localhost:${app.port}/facture'">Quitter</button>`);
  if (u.pathname === '/cadres' || u.pathname === '/cadres-tiers') return html(`<h1>Commande</h1><p id=r role=status>rien</p>
    <iframe title=paiement src="${u.pathname === '/cadres' ? '' : `http://localhost:${app.port}`}/cadre" width=400 height=200></iframe>
    <script>addEventListener('message', (e) => { r.textContent = e.data; })</script>`);
  if (u.pathname === '/cadre') return html(`<p>Montant 42 €</p><label>Carte <input id=c></label><label>Pays <select id=s><option>France<option>Belgique</select></label>
    <button onclick="parent.postMessage('payé '+c.value+' '+s.value,'*')">Payer</button><iframe title=interne srcdoc="<button onclick='parent.parent.postMessage(&quot;profond&quot;,&quot;*&quot;)'>Profond</button>"></iframe>`);
  if (u.pathname === '/dates') return html(`<label>Départ <input type=date id=d oninput="n.textContent='vu '+d.value"></label><label>Heure <input type=time id=h></label><label>Mois <input type=month id=m></label>
    <label>Volume <input type=range id=v min=0 max=10></label><p id=n></p>`);
  if (u.pathname === '/glisser') return html(`<li draggable=true ondragstart="event.dataTransfer.setData('text/plain','carte-7')">Carte 7</li>
    <div style="height:90px;width:240px;border:1px solid" ondragover="event.preventDefault()" ondrop="event.preventDefault();this.textContent='Reçu '+event.dataTransfer.getData('text/plain')">Zone Terminé</div>`);
  if (u.pathname !== '/') return html(`<p>page ${u.pathname} ${filler}</p>`);
  html(`<p>${filler}</p><p id=r role=status>vide</p><p id=n>0</p>
    <button onclick="r.textContent='chargement';fetch('/api/lent').then(x=>x.json()).then(j=>r.textContent=j.v)">Charger</button>
    <button onclick="fetch('/api/echec?jeton=SECRET',{method:'POST'})">Enregistrer</button>
    <button onclick="setTimeout(()=>{throw new Error('boum')})">Casser</button>
    <button onclick="setTimeout(()=>r.textContent='tardif',300)">Minuterie</button>
    <button onclick="fetch('/api/attente')">Ecouter</button>
    <ul><li>Ligne A <button onclick="n.textContent='A'">Supprimer</button></li><li>Ligne B <button onclick="n.textContent='B'">Supprimer</button></li></ul>
    <a href="/facture" target=_blank>Facture</a><button onclick="window.open('/popup')">Popup</button>
    <script>const cache = 'motcache';</script>`);
});

const clients = [];
async function open(project, env = {}) {
  const client = startClient({ project, env: { XDG_DATA_HOME: mkdtempSync(join(tmpdir(), 'spectra-fx-')), SPECTRA_ALLOW_HOSTS: `127.0.0.1:${app.port},localhost:${app.port}`, ...env } });
  clients.push(client);
  await client.init();
  return { client, call: async (n, a = {}) => { const o = await client.callTool(`browser_${n}`, a); return typeof o === 'string' ? o : JSON.stringify(o); } };
}
const timed = async (f) => { const t = performance.now(); const v = await f(); return [performance.now() - t, v]; };

async function actions() {
  const { call } = await open('fx');
  await call('launch', { headless: true });
  await call('navigate', { url: `${app.url}/` });

  const slow = await call('click', { ref: 'Charger' });
  check(slow.includes('+ RESULTAT') && !slow.includes('+ chargement'), 'un clic rend le résultat de SA requête (1,2 s), pas « chargement »', slow);
  const bad = await call('click', { ref: 'Enregistrer' });
  check(bad.includes('⚠ POST /api/echec → 422') && bad.includes('adresse déjà prise'), "un échec d'API est signalé avec sa raison", bad);
  check(!bad.includes('SECRET'), "les paramètres d'adresse ne sont pas recopiés", bad);
  const boom = await call('click', { ref: 'bouton Casser' });
  check(boom.includes('⚠ exception') && boom.includes('boum') && !boom.includes('/api/echec'), "une exception est signalée, sans l'erreur précédente", boom);
  const timer = await call('click', { ref: 'Minuterie' });
  check(timer.includes('+ tardif') && !timer.includes('⚠'), 'un effet différé par une minuterie est vu', timer);

  const twice = await call('click', { ref: 'Supprimer' });
  check(twice.startsWith('ERR ambigu') && /\[e\d+ button Supprimer\]/.test(twice), 'un libellé porté par deux boutons est refusé, avec leurs refs', twice);
  check((await call('evaluate', { expression: 'n.textContent' })).includes('0'), "… et rien n'a été cliqué");
  const near = await call('click', { ref: 'Suppr' });
  check(near.startsWith('ERR introuvable') && near.includes('Supprimer'), "un libellé approchant n'est jamais cliqué, mais proposé", near);
  const ctx = await call('click', { ref: 'Ligne B > Supprimer' });
  check(ctx.startsWith('ok') && (await call('evaluate', { expression: 'n.textContent' })).includes('B'), '« contexte > libellé » vise le bon', ctx);

  const [t1, o1] = await timed(() => call('click', { ref: 'Ecouter' }));
  const [t2, o2] = await timed(() => call('click', { ref: 'Ecouter' }));
  check(o1.includes('⏳') && o1.includes('/api/attente') && t1 < 7000, `une requête sans fin est plafonnée et signalée (${Math.round(t1)} ms)`, o1);
  check(o2.includes('⏳') && t2 < 3500, `… puis n'est plus attendue (${Math.round(t2)} ms)`, o2);

  const hidden = await call('wait_for', { text: 'motcache', timeout_ms: 500 });
  check(hidden.startsWith('TIMEOUT'), "wait_for ignore un mot qui n'est que dans un script", hidden);
}

async function tabs() {
  const { call } = await open('fx-tabs');
  await call('launch', { headless: true });
  for (const session of [undefined, 'agent-a']) {
    const who = session ?? 'session principale';
    if (session) await call('launch', { headless: true, session });
    await call('navigate', { url: `${app.url}/`, session });
    for (const [ref, path] of [['Facture', '/facture'], ['Popup', '/popup']]) {
      const o = await call('click', { ref, session });
      const id = o.match(/↗ nouvel onglet (p\w+)/)?.[1];
      check(!!id && o.includes(path), `${who} : l'onglet ouvert par « ${ref} » est annoncé`, o);
      const s = await call('snapshot', { page_id: id, session });
      check(s.includes(`page ${path}`), `${who} : … et lisible aussitôt`, s);
      await wait(1600); // au-delà du délai de resynchronisation des onglets
      const still = await call('evaluate', { expression: 'location.pathname', session });
      check(still.trim().replaceAll('"', '') === '/', `${who} : … sans déplacer l'agent, qui reste sur sa page`, still);
    }
  }
  check(!(await call('tabs', { action: 'list' })).split('\n').some((l) => l.includes('/popup') && l.startsWith('*')), "l'onglet actif de la session principale n'a pas changé");
}

async function pages() {
  const { call } = await open('fx-pages');
  await call('launch', { headless: true });
  // comparée à une page longue, Chrome déjà chaud : un seuil absolu dépendrait de la machine. Le défaut
  // ajoutait 2,4 s au moins ; sa variante « première page » est couverte par les tests de network.rs.
  await call('navigate', { url: `${app.url}/facture` });
  const [ref] = await timed(() => call('navigate', { url: `${app.url}/popup` }));
  const [ms, o] = await timed(() => call('navigate', { url: `${app.url}/connexion` }));
  check(o.includes('Connexion') && ms - ref < 1500, `une page courte s'ouvre sans attente inutile (${Math.round(ms)} ms, page longue ${Math.round(ref)} ms)`, o);
  await call('navigate', { url: `${app.url}/occupee` });
  const [leave, l] = await timed(() => call('click', { ref: 'Quitter' }));
  check(l.includes('page /facture') && !l.includes('⏳') && leave < 3500, `quitter une page occupée n'attend pas ses requêtes (${Math.round(leave)} ms)`, l);
  const spa = await call('navigate', { url: `${app.url}/spa` });
  check(spa.includes('Monté') && spa.includes('Entrer'), 'une page qui se monte après coup est attendue', spa);

  await call('navigate', { url: `${app.url}/parcours` });
  const seq = await call('act_sequence', { actions: [
    { op: 'click', ref: 'Commencer' }, { op: 'type', ref: 'Prénom', value: 'Zoé' }, { op: 'click', ref: 'Continuer' }, { op: 'wait', value: 'Bienvenue Zoé' },
  ] });
  check(seq.startsWith('ok 4 étapes') && seq.includes('Bienvenue Zoé'), 'un parcours sur trois écrans tient en un appel', seq);
  const stop = await call('act_sequence', { actions: [{ op: 'wait', value: 'jamais là' }] });
  check(stop.startsWith('ERR étape 0'), 'une attente non satisfaite arrête la séquence', stop);
}

async function frames() {
  const { call } = await open('fx-cadres');
  await call('launch', { headless: true });
  await call('navigate', { url: `${app.url}/facture` });
  const [ref, page] = await timed(() => call('navigate', { url: `${app.url}/cadres` }));
  check(page.includes('<iframe paiement>') && page.includes('Montant 42 €') && /\[e\d+ button Payer\]/.test(page), "le contenu d'une iframe du même site est lu", page);
  const paid = await call('act_sequence', { actions: [{ op: 'type', ref: 'Carte', value: '4242' }, { op: 'select_option', ref: 'Pays', value: 'Belgique' }, { op: 'click', ref: 'Payer' }] });
  check(paid.includes('payé 4242 Belgique'), '… et on y agit comme dans la page', paid);
  check((await call('click', { ref: 'Profond' })).includes('+ profond'), '… iframe imbriquée comprise');
  check((await call('wait_for', { text: 'Montant 42', timeout_ms: 800 })).startsWith('ok'), '… wait_for y voit le texte');

  const [ms, other] = await timed(() => call('navigate', { url: `${app.url}/cadres-tiers` }));
  check(/<iframe paiement \(localhost\) : autre site, contenu non lu>/.test(other), "une iframe d'un autre site est annoncée comme non lue", other);
  check(ms - ref < 1500, `… et ne retarde pas la page (${Math.round(ms)} ms, même site ${Math.round(ref)} ms)`, other);
  const lost = await call('click', { ref: 'Payer' });
  check(lost.startsWith('ERR introuvable') && lost.includes('localhost') && lost.includes('SPECTRA_FRAMES'), "… l'échec dit pourquoi", lost);

  const all = await open('fx-cadres-tous', { SPECTRA_FRAMES: 'all' });
  await all.call('launch', { headless: true });
  await all.call('navigate', { url: `${app.url}/cadres-tiers` });
  const far = await all.call('act_sequence', { actions: [{ op: 'type', ref: 'Carte', value: '4242' }, { op: 'click', ref: 'Payer' }] });
  check(far.includes('payé 4242 France'), 'SPECTRA_FRAMES=all : on agit aussi dans une iframe d\'un autre site', far);
}

async function fields() {
  const { call } = await open('fx-champs');
  await call('launch', { headless: true });
  const page = await call('navigate', { url: `${app.url}/dates` });
  check(/\[e\d+ date Départ\]/.test(page) && !page.includes('Month'), 'un champ date est un seul champ, avec son libellé', page);
  const typed = await call('type', { ref: 'Départ', text: '2026-03-14' });
  check(typed.startsWith('ok') && typed.includes('vu 2026-03-14'), "type y écrit la date et prévient la page", typed);
  const bad = await call('type', { ref: 'Départ', text: '14/03/2026' });
  check(bad.startsWith('ERR') && bad.includes('AAAA-MM-JJ'), "un format refusé est une erreur, jamais un « ok » sans effet", bad);
  await call('fill_form', { fields: [{ ref: 'Départ', value: '2026-05-01' }, { ref: 'Heure', value: '08:30' }, { ref: 'Mois', value: '2026-07' }, { ref: 'Volume', value: '7' }] });
  const got = await call('evaluate', { expression: '[d.value,h.value,m.value,v.value].join(" ")' });
  check(got.includes('2026-05-01 08:30 2026-07 7'), 'fill_form remplit date, heure, mois et curseur', got);

  await call('navigate', { url: `${app.url}/glisser` });
  const drop = await call('drag', { from_ref: 'Carte 7', to_ref: 'Zone Terminé' });
  check(drop.includes('Reçu carte-7'), 'glisser vers une zone sans rôle, désignée par son texte', drop);

  await call('tabs', { action: 'new', url: `${app.url}/popup` });
  const id = (await call('tabs', { action: 'list' })).match(/(p\w+) [^\n]*\/popup/)?.[1];
  const left = await call('tabs', { action: 'close', page_id: id });
  check(left.includes(`fermé ${id}`) && !left.includes('/popup'), "un onglet fermé n'est plus dans la liste", left);
}

async function tools() {
  const { client } = await open('fx-tools', { SPECTRA_TOOLS: 'core,-screenshot' });
  const list = await client.listTools();
  const names = list.map((t) => t.name);
  check(list.length === 16 && names.includes('browser_click') && !names.includes('browser_screenshot') && !names.includes('browser_audit'), 'SPECTRA_TOOLS réduit la liste', names.join(' '));
  const o = await client.callTool('browser_audit', {}).then((x) => JSON.stringify(x), (e) => String(e?.message ?? e));
  check(o.includes('SPECTRA_TOOLS'), "un outil retiré n'est pas appelable", o);
  const raw = JSON.stringify(list);
  const hello = (await client.send('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 't', version: '1' } })).result;
  check(hello?.serverInfo?.name === 'spectra', 'le serveur annonce son propre nom', JSON.stringify(hello?.serverInfo));
  check(!raw.includes('$schema') && !raw.includes('"null"'), 'les schémas sont allégés');
}

try {
  await Promise.all([actions(), tabs(), pages(), frames(), fields(), tools()]);
} catch (e) {
  check(false, 'erreur inattendue', e?.stack ?? e);
} finally {
  await Promise.all(clients.map((c) => c.callTool('browser_sessions', { action: 'close_all' }).catch(() => {})));
}
console.log(`\n=== RESULTAT: ${passed} OK, ${failed} ECHEC(S) ===`);
process.exit(failed ? 1 : 0);
