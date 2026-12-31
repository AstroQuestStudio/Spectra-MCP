// Banc d'essai : Spectra contre Playwright MCP (@playwright/mcp), même Chromium, mêmes pages locales.
//   SPECTRA_EXE=<binaire> node tests/bench-playwright.mjs <chemin du cli.js de Playwright MCP>
// Réglages : CHROME (défaut /opt/pw-browsers/chromium), RUNS (5), ONLY=a,d, TRACE=1 (affiche chaque réponse).
// Les appels sont écrits à la main, sans LLM. Règle : une ref ou un libellé ne sert que s'il figure dans
// une réponse déjà reçue ; le succès est lu côté serveur (ou dans le texte reçu pour les lectures).
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { EXE, checkExe, serve, sleep, startClient } from './lib/mcp.mjs';

checkExe();
const PW_CLI = process.argv[2] && resolve(process.argv[2]);
if (!PW_CLI) { console.error('usage : SPECTRA_EXE=… node tests/bench-playwright.mjs <cli.js de @playwright/mcp>'); process.exit(2); }
const CHROME = process.env.CHROME || '/opt/pw-browsers/chromium';
const RUNS = Number(process.env.RUNS || 5);
const ROOT = process.getuid?.() === 0;
const work = mkdtempSync(join(tmpdir(), 'bench-pw-'));
const spectraExe = resolve(EXE);
process.chdir(work); // Playwright MCP écrit ses instantanés dans le dossier courant

// ---------------------------------------------------------------- application de test
const events = new Map(); // id d'exécution -> [{k, v}]
const secrets = new Map(); // id d'exécution -> jeton que seul le serveur connaît
const secret = (r) => secrets.get(r) ?? secrets.set(r, `JT${Math.random().toString(36).slice(2, 9).toUpperCase()}`).get(r);
const ARTICLE = Array.from({ length: 30 }, (_, i) =>
  `<h2>Section ${i + 1}</h2><p>Repère R${i + 1}-${(i * 7919) % 997}. ${'La mesure porte sur la taille réellement lue par l’agent. '.repeat(4)}</p>`).join('');
const MARKS = Array.from({ length: 30 }, (_, i) => `R${i + 1}-${(i * 7919) % 997}`);
const INVOICES = Array.from({ length: 25 }, (_, i) => `FAC-${1000 + i * 37}`);

let other = ''; // seconde origine (localhost) pour le cadre tiers
const app = await serve(async (req, res) => {
  const u = new URL(req.url, 'http://x');
  const r = u.searchParams.get('r') || '';
  const html = (b) => { res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' }); res.end(`<!doctype html><meta charset=utf-8><title>${u.pathname.slice(1)}</title>${b}`); };
  const json = (s, o) => { res.writeHead(s, { 'content-type': 'application/json' }); res.end(JSON.stringify(o)); };
  const rec = (k, v) => { if (!events.has(r)) events.set(r, []); events.get(r).push({ k, v }); };
  const post = (k, v) => `fetch('/ev?r=${r}&k=${k}',{method:'POST',body:${v ?? "''"}})`;
  let body = '';
  for await (const c of req) body += c;
  if (u.pathname === '/ev') { rec(u.searchParams.get('k'), body); return json(200, {}); }
  if (u.pathname === '/api/lent') { await sleep(1200); return json(200, { v: secret(r) }); }
  if (u.pathname === '/api/echec') { rec('echec', ''); return json(422, { erreur: `adresse déjà prise (${secret(r)})` }); }
  if (u.pathname === '/login') return html(`<h1>Connexion</h1><form onsubmit="event.preventDefault();${post('login', 'JSON.stringify([m.value,p.value])')}.then(()=>z.innerHTML='<h1>Bienvenue</h1>')">
    <div id=z><label>E-mail <input id=m type=email></label><label>Mot de passe <input id=p type=password></label><button>Se connecter</button></div></form>`);
  if (u.pathname === '/formulaire') return html(`<h1>Commande</h1><form onsubmit="event.preventDefault();${post('form', 'JSON.stringify(Object.fromEntries(new FormData(this)))')}.then(()=>s.textContent='Envoyé')">
    <label>Nom <input name=nom></label><label>Courriel <input name=mail type=email></label><label>Quantité <input name=qte type=number></label>
    <label>Pays <select name=pays><option>France</option><option>Belgique</option><option>Suisse</option></select></label>
    <label><input type=checkbox name=news> Newsletter</label>
    <fieldset><legend>Livraison</legend><label><input type=radio name=liv value=std checked> Standard</label><label><input type=radio name=liv value=exp> Express</label></fieldset>
    <label>Message <textarea name=msg></textarea></label><label>Date <input type=date name=date></label><button>Envoyer</button></form><p id=s role=status></p>`);
  if (u.pathname === '/lent') return html(`<h1>Rapport</h1><button onclick="s.textContent='chargement';fetch('/api/lent?r=${r}').then(x=>x.json()).then(j=>s.textContent='Total '+j.v)">Charger</button><p id=s role=status>vide</p>`);
  if (u.pathname === '/echec') return html(`<h1>Compte</h1><button onclick="fetch('/api/echec?r=${r}',{method:'POST'})">Enregistrer</button>`);
  if (u.pathname === '/onglet') return html(`<h1>Accueil</h1><a href="/facture?r=${r}" target=_blank>Voir la facture</a>`);
  if (u.pathname === '/facture') return html(`<h1>Facture</h1><p>Référence ${secret(r)}</p><p>Total 42 €</p>`);
  if (u.pathname === '/table') return html(`<h1>Clients</h1><table>${Array.from({ length: 200 }, (_, i) =>
    `<tr><td>Client ${i}</td><td>Ville ${i % 9}</td><td><button onclick="${post('row', `'${i}'`)};this.textContent='Fait'">Désactiver</button></td></tr>`).join('')}</table>`);
  if (u.pathname === '/parcours') return html(`<h1>Inscription</h1><div id=z><button onclick="un()">Commencer</button></div><script>
    const apres=f=>setTimeout(f,400);
    function un(){z.textContent='…';apres(()=>z.innerHTML='<label>Prénom <input id=p></label><button onclick="deux()">Continuer</button>')}
    function deux(){const v=p.value;${post('prenom', 'v')};z.textContent='…';apres(()=>z.innerHTML='<label><input type=checkbox id=c> Accepter les conditions</label><button onclick="trois()">Terminer</button>')}
    function trois(){${post('fin', 'String(c.checked)')};z.textContent='…';apres(()=>z.textContent='Inscription ${secret(r)}')}</script>`);
  if (u.pathname === '/article') return html(`<nav><a href=#>Accueil</a> <a href=#>Blog</a></nav><article><h1>Long article</h1>${ARTICLE}</article><footer>pied de page</footer>`);
  if (u.pathname === '/cadre' || u.pathname === '/cadre-tiers') {
    const origin = u.pathname === '/cadre' ? '' : other;
    return html(`<h1>Paiement</h1><p>Module intégré ci-dessous.</p><iframe src="${origin}/dans-cadre?r=${r}" width=400 height=120></iframe>
    <script>addEventListener('message',e=>{if(e.data==='paye')${post('cadre')}})</script>`);
  }
  if (u.pathname === '/dans-cadre') return html(`<button onclick="parent.postMessage('paye','*')">Valider le paiement</button>`);
  if (u.pathname === '/ombre') return html(`<h1>Composant</h1><div id=h></div><script>h.attachShadow({mode:'open'}).innerHTML='<button>Confirmer la commande</button>';h.shadowRoot.firstChild.onclick=()=>${post('ombre')}</script>`);
  if (u.pathname === '/glisser') return html(`<h1>Tableau</h1><ul><li draggable=true ondragstart="event.dataTransfer.setData('text/plain','carte-7')">Carte 7</li></ul>
    <div style="border:1px solid;height:90px;width:240px" ondragover="event.preventDefault()" ondrop="event.preventDefault();${post('drop', "event.dataTransfer.getData('text/plain')")};this.textContent='Déposé'">Zone Terminé</div>`);
  if (u.pathname === '/pages') return html(`<h1>Factures</h1><ul id=l></ul><p id=n></p><button id=b>Suivant</button><script>
    const all=${JSON.stringify(INVOICES)};let k=0;const show=()=>{l.innerHTML=all.slice(k*5,k*5+5).map(x=>'<li>'+x+'</li>').join('');n.textContent='Page '+(k+1)+' / 5';b.disabled=k===4};
    b.onclick=()=>{k++;show()};show()</script>`);
  res.writeHead(404); res.end();
});
other = `http://localhost:${app.port}`;

// ---------------------------------------------------------------- serveurs MCP
async function start(side, extraEnv = {}) {
  const t0 = performance.now();
  const client = side === 'spectra'
    ? startClient({ command: [spectraExe], env: { SPECTRA_CHROME_PATH: CHROME, XDG_DATA_HOME: mkdtempSync(join(work, 'xdg-')), SPECTRA_ALLOW_HOSTS: `127.0.0.1:${app.port},localhost:${app.port}`, ...(ROOT ? { SPECTRA_NO_SANDBOX: '1' } : {}), ...extraEnv } })
    : startClient({ command: [process.execPath, PW_CLI, '--headless', '--isolated', ...(ROOT ? ['--no-sandbox'] : []), '--executable-path', CHROME] });
  const hello = await client.send('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'bench', version: '1' } });
  client.proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
  const call = async (name, args = {}) => {
    const res = await client.send('tools/call', { name, arguments: args });
    const text = res.result?.content?.map((c) => c.text ?? `[${c.type}]`).join('\n') ?? JSON.stringify(res.error);
    return text;
  };
  if (side === 'spectra') await call('browser_launch', { headless: true });
  const stop = async () => {
    await call(side === 'spectra' ? 'browser_sessions' : 'browser_close', side === 'spectra' ? { action: 'close_all' } : {}).catch(() => {});
    const gone = new Promise((r) => client.proc.once('exit', r));
    client.close();
    await Promise.race([gone, sleep(3000)]);
  };
  return { side, client, call, stop, t0, version: hello.result?.serverInfo?.version };
}

// ---------------------------------------------------------------- outils d'analyse des réponses
const must = (text, re) => { const m = text.match(re); if (!m) throw new Error(`absent de la réponse : ${re}`); return m[1]; };
const spRef = (t, label) => must(t, new RegExp(`\\[(e\\d+) [a-z]+ ${label}[ \\]]`));
const pwRef = (t, role, name) => must(t, new RegExp(`${role} "${name}"[^\\n]*?\\[ref=(\\w+)\\]`));
const code = (body) => ({ code: `async (page) => { ${body} }` });

// ---------------------------------------------------------------- scénarios
// go(url) ouvre la page, call() appelle un outil ; les deux comptent. ok(ev, seen, r) juge le résultat.
const has = (ev, k, v) => !!ev.find((e) => e.k === k && (v === undefined || e.v === v));
const FORM = { nom: 'Zoé Martin', mail: 'zoe@example.com', qte: '3', pays: 'Belgique', news: 'on', liv: 'exp', msg: 'Sonnez deux fois', date: '2026-03-04' };

const SCENARIOS = [
  { id: 'a', name: 'Connexion (page courte)', path: '/login',
    ok: (ev) => has(ev, 'login', JSON.stringify(['zoe@example.com', 's3cret!'])),
    async spectra({ go, call }) {
      await go();
      await call('browser_act_sequence', { actions: [
        { op: 'type', ref: 'E-mail', value: 'zoe@example.com' }, { op: 'type', ref: 'Mot de passe', value: 's3cret!' }, { op: 'click', ref: 'Se connecter' }] });
    },
    async pw({ go, call }) {
      await go(); await call('browser_snapshot');
      await call('browser_run_code_unsafe', code(`await page.getByRole('textbox',{name:'E-mail'}).fill('zoe@example.com'); await page.getByRole('textbox',{name:'Mot de passe'}).fill('s3cret!'); await page.getByRole('button',{name:'Se connecter'}).click();`));
    } },

  { id: 'b', name: 'Formulaire (8 champs, date comprise)', path: '/formulaire',
    ok: (ev) => { const f = ev.find((e) => e.k === 'form'); if (!f) return false; const v = JSON.parse(f.v); return Object.keys(FORM).every((k) => v[k] === FORM[k]); },
    async spectra({ go, call }) {
      await go();
      await call('browser_act_sequence', { actions: [
        { op: 'type', ref: 'Nom', value: FORM.nom }, { op: 'type', ref: 'Courriel', value: FORM.mail }, { op: 'type', ref: 'Quantité', value: FORM.qte },
        { op: 'select_option', ref: 'Pays', value: FORM.pays }, { op: 'click', ref: 'Newsletter' }, { op: 'click', ref: 'Express' },
        { op: 'type', ref: 'Message', value: FORM.msg }, { op: 'type', ref: 'Date', value: FORM.date }, { op: 'click', ref: 'Envoyer' }] });
    },
    async pw({ go, call }) {
      await go(); await call('browser_snapshot');
      await call('browser_run_code_unsafe', code(`const t=(n,v)=>page.getByRole('textbox',{name:n}).fill(v);
        await t('Nom','${FORM.nom}'); await t('Courriel','${FORM.mail}'); await page.getByRole('spinbutton',{name:'Quantité'}).fill('3');
        await page.getByRole('combobox',{name:'Pays'}).selectOption('Belgique'); await page.getByRole('checkbox',{name:'Newsletter'}).check();
        await page.getByRole('radio',{name:'Express'}).check(); await t('Message','${FORM.msg}'); await t('Date','${FORM.date}');
        await page.getByRole('button',{name:'Envoyer'}).click();`));
    } },

  { id: 'c', name: 'Clic puis résultat après fetch 1,2 s', path: '/lent',
    ok: (ev, seen, r) => seen.includes(secret(r)),
    async spectra({ go, call }, r) {
      await go(); const out = await call('browser_click', { ref: 'Charger' });
      if (!out.includes(secret(r))) await call('browser_wait_for', { text: 'Total' });
    },
    async pw({ go, call }, r) {
      await go(); const s = await call('browser_snapshot');
      const out = await call('browser_click', { target: pwRef(s, 'button', 'Charger') });
      if (!out.includes(secret(r))) { await call('browser_wait_for', { time: 1 }); await call('browser_snapshot'); }
    } },

  { id: 'd', name: 'Clic qui finit en HTTP 422 (raison JSON)', path: '/echec',
    ok: (ev, seen, r) => seen.includes(secret(r)),
    async spectra({ go, call, note }, r) {
      await go(); const out = await call('browser_click', { ref: 'Enregistrer' });
      note(out.includes(secret(r)) ? 'raison dans la réponse du clic' : 'raison absente de la réponse du clic');
    },
    async pw({ go, call, note }, r) {
      await go(); const s = await call('browser_snapshot');
      const out = await call('browser_click', { target: pwRef(s, 'button', 'Enregistrer') });
      note(out.includes(secret(r)) ? 'raison dans la réponse du clic' : /Console: \d+ errors/.test(out) ? 'clic : seulement « Console: 1 errors », sans raison' : 'clic : aucun signe d’échec');
      const list = await call('browser_network_requests', { static: false });
      await call('browser_network_request', { index: Number(must(list, /(\d+)\. \[POST\][^\n]*422/)), part: 'response-body' });
    } },

  { id: 'e', name: 'Lien ouvrant un onglet, le lire', path: '/onglet',
    ok: (ev, seen, r) => seen.includes(secret(r)),
    async spectra({ go, call }) {
      await go(); const out = await call('browser_click', { ref: 'Voir la facture' });
      await call('browser_tabs', { action: 'select', page_id: must(out, /page_id=(\w+)/) });
      await call('browser_snapshot');
    },
    async pw({ go, call }) {
      await go(); const s = await call('browser_snapshot');
      const out = await call('browser_click', { target: pwRef(s, 'link', 'Voir la facture') });
      await call('browser_tabs', { action: 'select', index: Number(must(out, /- (\d+): \[facture\]/)) });
      await call('browser_snapshot');
    } },

  { id: 'f', name: 'Une ligne parmi 200, agir dessus', path: '/table',
    ok: (ev) => has(ev, 'row', '137') && ev.filter((e) => e.k === 'row').length === 1,
    async spectra({ go, call }) { await go(); await call('browser_click', { ref: 'Client 137 > Désactiver' }); },
    async pw({ go, call }) {
      await go(); const found = await call('browser_find', { text: 'Client 137' });
      await call('browser_click', { target: must(found, /cell "Client 137"[\s\S]*?button "Désactiver" \[ref=(\w+)\]/) });
    } },

  { id: 'g', name: 'Parcours en 3 écrans', path: '/parcours',
    ok: (ev, seen, r) => has(ev, 'prenom', 'Zoé') && has(ev, 'fin', 'true') && seen.includes(secret(r)),
    async spectra({ go, call }, r) {
      // Écrans montés par une minuterie de 400 ms : quand la réponse montre encore « … », l'agent reprend
      // un instantané. Les 500 ms d'attente avant (comptées) tiennent lieu de temps de réflexion du LLM.
      const settled = async (out, re) => { if (re.test(out)) return; await sleep(500); await call('browser_snapshot'); };
      await go(); await settled(await call('browser_click', { ref: 'Commencer' }), /Prénom/);
      await settled(await call('browser_act_sequence', { actions: [{ op: 'type', ref: 'Prénom', value: 'Zoé' }, { op: 'click', ref: 'Continuer' }] }), /Accepter les conditions/);
      await settled(await call('browser_act_sequence', { actions: [{ op: 'click', ref: 'Accepter les conditions' }, { op: 'click', ref: 'Terminer' }] }), new RegExp(secret(r)));
    },
    async pw({ go, call }, r) {
      await go(); const s = await call('browser_snapshot');
      await call('browser_click', { target: pwRef(s, 'button', 'Commencer') });
      await call('browser_run_code_unsafe', code(`await page.getByRole('textbox',{name:'Prénom'}).fill('Zoé'); await page.getByRole('button',{name:'Continuer'}).click();`));
      const out = await call('browser_run_code_unsafe', code(`await page.getByRole('checkbox',{name:'Accepter les conditions'}).check(); await page.getByRole('button',{name:'Terminer'}).click();`));
      if (!out.includes(secret(r))) { await call('browser_wait_for', { time: 1 }); await call('browser_snapshot'); }
    } },

  { id: 'h', name: 'Lire un long article (30 sections)', path: '/article',
    ok: (ev, seen) => MARKS.every((m) => seen.includes(m)),
    async spectra({ go, call }) { await go(); await call('browser_read', { max_chars: 20000 }); },
    // innerText plutôt que l'instantané : la voie la plus courte et la plus petite pour Playwright MCP.
    async pw({ go, call }) { await go(); await call('browser_evaluate', { function: '() => document.body.innerText' }); } },

  { id: 'i1', name: 'Bouton dans un iframe (même origine)', path: '/cadre',
    ok: (ev) => has(ev, 'cadre'),
    async spectra(t) { await spectraFrame(t); },
    async pw(t) { await pwClick(t, 'Valider le paiement'); } },

  { id: 'i2', name: 'Bouton dans un iframe (autre origine)', path: '/cadre-tiers',
    ok: (ev) => has(ev, 'cadre'),
    async spectra(t) { await spectraFrame(t); },
    async pw(t) { await pwClick(t, 'Valider le paiement'); } },

  { id: 'j', name: 'Bouton dans un shadow DOM', path: '/ombre',
    ok: (ev) => has(ev, 'ombre'),
    async spectra({ go, call }) { await go(); await call('browser_click', { ref: 'Confirmer la commande' }); },
    async pw(t) { await pwClick(t, 'Confirmer la commande'); } },

  { id: 'k', name: 'Glisser-déposer (HTML5) vers une zone', path: '/glisser',
    ok: (ev) => has(ev, 'drop', 'carte-7'),
    async spectra({ go, call }) { await go(); await call('browser_drag', { from_ref: 'Carte 7', to_ref: 'Zone Terminé' }); },
    async pw({ go, call }) {
      await go(); const s = await call('browser_snapshot');
      await call('browser_drag', { startTarget: must(s, /listitem \[ref=(\w+)\]: Carte 7/), endTarget: must(s, /\[ref=(\w+)\]: Zone Terminé/) });
    } },

  { id: 'l', name: 'Relever 5 pages d’une liste paginée', path: '/pages',
    ok: (ev, seen) => INVOICES.every((x) => seen.includes(x)),
    async spectra({ go, call }) {
      await go();
      await call('browser_evaluate', { expression: `(async()=>{const out=[];for(;;){out.push(document.body.innerText);const b=[...document.querySelectorAll('button')].find(b=>b.textContent==='Suivant');if(b.disabled)return out.join('\\n');b.click();await new Promise(r=>setTimeout(r,50))}})()` });
    },
    async pw({ go, call }) {
      await go(); await call('browser_snapshot');
      await call('browser_run_code_unsafe', code(`const out=[]; for(;;){ out.push(await page.getByRole('list').innerText()); const b=page.getByRole('button',{name:'Suivant'}); if(await b.isDisabled()) return out.join('\\n'); await b.click(); }`));
    } },
];

async function spectraFrame({ go, call, note }) {
  await go();
  const out = await call('browser_click', { ref: 'Valider le paiement' });
  if (out.startsWith('ok')) return;
  note(out.split('\n')[0]);
}
async function pwClick({ go, call }, name) {
  await go(); const s = await call('browser_snapshot');
  await call('browser_click', { target: pwRef(s, 'button', name) });
}

// ---------------------------------------------------------------- exécution
async function runOne(server, sc, r) {
  let calls = 0, chars = 0, seen = '', notes = [], error = '';
  const call = async (name, args = {}) => {
    const text = await server.call(name, args);
    calls++; chars += text.length; seen += text + '\n';
    if (process.env.TRACE) console.log(`--- ${server.side} ${sc.id} ${name} ${JSON.stringify(args).slice(0, 200)} (${text.length})\n${text.slice(0, 1200)}`);
    return text;
  };
  const go = () => call('browser_navigate', { url: `${app.url}${sc.path}?r=${r}` });
  const t0 = performance.now();
  try { await sc[server.side]({ go, call, note: (n) => notes.push(n) }, r); }
  catch (e) { error = e.message; }
  const ms = performance.now() - t0;
  await sleep(100); // laisser arriver les requêtes parties de la page (hors mesure)
  const ok = !!sc.ok(events.get(r) ?? [], seen, r);
  // Hors mesure : refermer l'onglet ouvert par le scénario e.
  if (sc.id === 'e') {
    if (server.side === 'pw') await server.call('browser_tabs', { action: 'close' });
    else {
      const cur = (await server.call('browser_tabs', { action: 'list' })).match(/^\*\s+(\w+)[^\n]*\/facture/m)?.[1];
      if (cur) await server.call('browser_tabs', { action: 'close', page_id: cur });
    }
  }
  return { calls, chars, ms, ok, notes, error };
}

const median = (a) => { const s = [...a].sort((x, y) => x - y); return s.length % 2 ? s[(s.length - 1) / 2] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2; };
const tok = (c) => Math.round(c / 3.5);
const dirSize = (d) => { try { return readdirSync(d).reduce((n, f) => n + statSync(join(d, f)).size, 0); } catch { return 0; } };
const SIDES = ['spectra', 'pw'];
const servers = [];
try {
  const pwVersion = JSON.parse(readFileSync(join(dirname(PW_CLI), 'package.json'), 'utf8')).version;
  const chromeVersion = execFileSync(CHROME, ['--version']).toString().trim();

  // Démarrage à froid : lancement du process → première page rendue.
  const cold = { spectra: [], pw: [] };
  for (let i = 0; i < RUNS; i++) {
    for (const side of i % 2 ? [...SIDES].reverse() : SIDES) {
      const s = await start(side);
      const out = await s.call('browser_navigate', { url: `${app.url}/facture?r=cold` });
      cold[side].push(performance.now() - s.t0);
      if (!out.includes('/facture')) throw new Error(`${side} : première page en échec : ${out}`);
      await s.stop();
    }
  }

  // Taille de la liste d'outils.
  const list = {};
  for (const [key, side, env] of [['spectra', 'spectra'], ['pw', 'pw'], ['core', 'spectra', { SPECTRA_TOOLS: 'core' }]]) {
    const s = await start(side, env);
    const tools = await s.client.listTools();
    list[key] = { n: tools.length, chars: JSON.stringify(tools).length };
    await s.stop();
  }

  const live = {};
  for (const side of SIDES) { live[side] = await start(side); servers.push(live[side]); }
  const results = [];
  for (const sc of SCENARIOS.filter((s) => !process.env.ONLY || process.env.ONLY.split(',').includes(s.id))) {
    const runs = { spectra: [], pw: [] };
    for (let i = 0; i < RUNS; i++) {
      for (const side of i % 2 ? [...SIDES].reverse() : SIDES) runs[side].push(await runOne(live[side], sc, `${sc.id}-${side}-${i}`));
    }
    results.push({ sc, runs });
  }

  console.log(`Spectra ${live.spectra.version} (${spectraExe}) | @playwright/mcp ${pwVersion} | ${chromeVersion} | node ${process.version} | ${RUNS} passes | ${new Date().toISOString().slice(0, 10)}`);
  console.log('\n| Scénario | Appels S / PW | Caractères lus S / PW | ~Jetons S / PW | Temps médian ms S / PW | Succès S / PW |');
  console.log('|---|---|---|---|---|---|');
  const total = { spectra: { calls: 0, chars: 0, ms: 0, ok: 0 }, pw: { calls: 0, chars: 0, ms: 0, ok: 0 } };
  for (const { sc, runs } of results) {
    const m = {};
    for (const side of SIDES) {
      const a = runs[side];
      m[side] = { calls: median(a.map((x) => x.calls)), chars: Math.round(median(a.map((x) => x.chars))), ms: Math.round(median(a.map((x) => x.ms))), ok: a.filter((x) => x.ok).length };
      for (const k of ['calls', 'chars', 'ms', 'ok']) total[side][k] += m[side][k];
    }
    const { spectra: s, pw: p } = m;
    console.log(`| ${sc.id}. ${sc.name} | ${s.calls} / ${p.calls} | ${s.chars} / ${p.chars} | ${tok(s.chars)} / ${tok(p.chars)} | ${s.ms} / ${p.ms} | ${s.ok}/${RUNS} / ${p.ok}/${RUNS} |`);
  }
  const { spectra: s, pw: p } = total;
  console.log(`| **Total** | ${s.calls} / ${p.calls} | ${s.chars} / ${p.chars} | ${tok(s.chars)} / ${tok(p.chars)} | ${s.ms} / ${p.ms} | ${s.ok}/${RUNS * results.length} / ${p.ok}/${RUNS * results.length} |`);
  console.log(`\nListe d'outils : Spectra ${list.spectra.n} outils, ${list.spectra.chars} car. (~${tok(list.spectra.chars)} j) ; SPECTRA_TOOLS=core ${list.core.n} outils, ${list.core.chars} car. (~${tok(list.core.chars)} j) ; Playwright MCP ${list.pw.n} outils, ${list.pw.chars} car. (~${tok(list.pw.chars)} j)`);
  console.log(`Démarrage à froid jusqu'à la première page (médiane, ms) : Spectra ${Math.round(median(cold.spectra))} ; Playwright MCP ${Math.round(median(cold.pw))}`);
  console.log(`Fichiers écrits par Playwright MCP (.playwright-mcp, non comptés car non lus) : ${dirSize(join(work, '.playwright-mcp'))} octets`);
  console.log('\nRemarques :');
  for (const { sc, runs } of results) for (const side of SIDES) {
    const notes = [...new Set(runs[side].flatMap((x) => [...x.notes, ...(x.error ? [`ERREUR ${x.error.slice(0, 200)}`] : [])]))];
    const ms = runs[side].map((x) => Math.round(x.ms));
    for (const n of notes) console.log(`- ${sc.id} ${side} : ${n}`);
    if (Math.max(...ms) > 2 * median(ms) && Math.max(...ms) - median(ms) > 200) console.log(`- ${sc.id} ${side} : temps dispersés ${ms.join(' ')}`);
  }
} finally {
  for (const s of servers) await s.stop();
  app.server.close();
  rmSync(work, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
process.exit(0);
