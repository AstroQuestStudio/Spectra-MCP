// Tests de fumée de Spectra : protocole MCP stdio réel (pas de mock), vrai Chrome sans fenêtre,
// pages servies en http local (pas file:// : pas de vrai jar de cookies, et file: est refusé par la
// politique réseau).
//
// Contrat de couverture : la liste `tools/list` du serveur doit être EXACTEMENT l'union de COVERED
// et EXCLUDED ci-dessous. Un outil ajouté ou retiré sans mise à jour de ce fichier fait échouer la
// suite ; chaque outil de COVERED doit en plus avoir été appelé au moins une fois (contrôle final),
// avec une assertion sur le résultat réel, pas seulement l'absence d'erreur.
//
// Les refs [eN] sont stables (valables tant que l'élément existe) ; on cherche pourtant la ref juste
// avant de s'en servir (browser_find, le moins cher) : le test ne dépend pas de cette garantie.
//
// Usage : node tests/smoke.mjs
// Binaire : target/release/spectra-server(.exe) par défaut ; variable SPECTRA_EXE pour en cibler un autre.
// Les tests de sécurité et d'agents concurrents sont dans tests/security.mjs et tests/agents.mjs.
import { readFileSync, mkdtempSync, writeFileSync, mkdirSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { REPO_ROOT, assert, checkExe, failureCount, serve, sleep, startClient } from './lib/mcp.mjs';

checkExe();
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const FIXTURE_PAGE = path.join(__dirname, 'fixtures', 'smoke-page.html');
const UPLOAD_FIXTURE = path.join(__dirname, 'fixtures', 'upload-sample.txt');
const DESIGN_PROFILE = path.join(REPO_ROOT, 'docs', 'design-profile.example.json');

// Garde-fou : une suite qui reste bloquée (Chrome absent, outil accroché) échoue au lieu de pendre.
const watchdog = setTimeout(() => { console.error('FATAL — délai global de 6 min dépassé'); process.exit(1); }, 6 * 60 * 1000);

// ───────────────────────── contrat de couverture ─────────────────────────
const COVERED = [
  'browser_launch', 'browser_snapshot', 'browser_navigate', 'browser_click', 'browser_type',
  'browser_fill_form', 'browser_select_option', 'browser_hover', 'browser_screenshot', 'browser_find',
  'browser_read', 'browser_press', 'browser_scroll', 'browser_wait_for', 'browser_console_messages',
  'browser_network_requests', 'browser_network_request_detail', 'browser_evaluate', 'browser_tabs',
  'browser_audit', 'browser_source', 'browser_visual', 'browser_recipe', 'browser_suite',
  'browser_budget', 'browser_context', 'browser_file_upload', 'browser_storage_state', 'browser_drag',
  'browser_run_recipe', 'browser_sessions', 'browser_report', 'browser_dialog', 'browser_hmr',
  'browser_prove', 'browser_design_review', 'browser_render', 'browser_act_sequence',
];
// Outil exposé mais volontairement non appelé ici : { nom: 'raison écrite' }. Aucun pour l'instant.
const EXCLUDED = {};

// ───────────────────────── pages de test ─────────────────────────
const FIXTURE = readFileSync(FIXTURE_PAGE, 'utf8').replace(
  '</body>',
  `<script>window.__keys='';document.addEventListener('keydown',e=>{window.__keys+=e.key+';'});</script>
<div style="height:2500px"></div><p id="bottom">tout en bas</p></body>`,
);
const PROVE_PAGE = `<!doctype html><html lang="fr"><head><meta charset="utf-8"><title>Page preuve</title><link rel="icon" href="data:,"></head>
<body><main><h1>Parcours</h1><button id="valider" onclick="document.getElementById('o').textContent='Bonjour'">Valider</button><p id="o">…</p></main></body></html>`;
const SPA_PAGE = `<!doctype html><html lang="fr"><head><meta charset="utf-8"><title>Rendu JS</title><link rel="icon" href="data:,"></head>
<body><p id="a">avant</p><script>fetch('/api/ping').then(r=>r.json()).then(d=>{document.getElementById('a').textContent='rendu-js-'+d.pong})</script></body></html>`;

const app = await serve((req, res) => {
  const url = req.url.split('?')[0];
  if (url === '/api/ping') { res.writeHead(200, { 'Content-Type': 'application/json' }); res.end(JSON.stringify({ pong: true })); return; }
  if (url === '/api/missing') { res.writeHead(404, { 'Content-Type': 'application/json' }); res.end('{"error":"absent"}'); return; }
  if (url === '/favicon.ico') { res.writeHead(204); res.end(); return; }
  const html = url === '/prove' ? PROVE_PAGE : url === '/spa' ? SPA_PAGE : FIXTURE;
  res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
  res.end(html);
});
const PAGE = `${app.url}/`;
const PROVE_URL = `${app.url}/prove`;

// Dossier projet jetable : sert de clé de projet à tous les appels, donc de racine à `.spectra/`
// (recettes, preuves, références visuelles, revues de design, rendus).
const PROJECT = mkdtempSync(path.join(tmpdir(), 'spectra-smoke-'));
const RECIPES = path.join(PROJECT, '.spectra', 'recipes');
mkdirSync(RECIPES, { recursive: true });
writeFileSync(path.join(RECIPES, 'ping.mjs'), 'export default async function ping(ctx, args) { return { ok: true, echoed: args }; }\n');
writeFileSync(path.join(RECIPES, 'p.json'), JSON.stringify({
  name: 'p', description: 'valider puis vérifier le texte', start_url: PROVE_URL,
  steps: [{ op: 'click', t: { role: 'button', name: 'Valider' } }, { op: 'expect', v: 'Bonjour' }],
  checks: { console_errors: true },
}, null, 2));
writeFileSync(path.join(RECIPES, 'echec.json'), JSON.stringify({
  name: 'echec', start_url: PROVE_URL,
  steps: [{ op: 'expect', v: 'texte-qui-nexiste-nulle-part-xyz' }],
  checks: { console_errors: true },
}, null, 2));

// ───────────────────────── client et aides ─────────────────────────
const client = startClient({
  project: PROJECT,
  env: {
    SPECTRA_ALLOW_HOSTS: '127.0.0.1:*',
    SPECTRA_BASE_URL: '',
    SPECTRA_NET_POLICY: '',
    SPECTRA_DIALOG_TIMEOUT_S: '8',
    SPECTRA_COST: '0',
  },
});
await client.init();

const called = new Set();
const call = (name, args = {}, opts) => { called.add(name); return client.callTool(name, args, opts); };
const isErr = (r) => (typeof r === 'string' ? r.startsWith('ERR') : !!r?.__error);
const str = (r) => (typeof r === 'string' ? r : JSON.stringify(r));
const has = (r, sub) => str(r).includes(sub);
const ev = async (expression) => str(await call('browser_evaluate', { expression }));
const refOf = (text) => String(text).match(/\[(e\d+) /)?.[1] ?? null;
async function findRef(query, role) {
  const r = await call('browser_find', role ? { query, role } : { query });
  return refOf(r);
}
async function tabs() {
  const r = await call('browser_tabs', { action: 'list' });
  const rows = String(r).split('\n').map((l) => l.match(/^([* ]) (\S+) (\S{3}) (.*) — (\S+)$/)).filter(Boolean);
  return rows.map((m) => ({ active: m[1] === '*', id: m[2], title: m[4], url: m[5] }));
}

// ───────────────────────── 0. couverture ─────────────────────────
console.log('\n=== couverture : outils exposés = outils déclarés ===');
const exposed = (await client.listTools()).map((t) => t.name).sort();
const declared = new Set([...COVERED, ...Object.keys(EXCLUDED)]);
const overlap = COVERED.filter((n) => n in EXCLUDED);
const undeclared = exposed.filter((n) => !declared.has(n));
const stale = [...declared].filter((n) => !exposed.includes(n));
assert(exposed.length > 0 && exposed.every((n) => /^browser_[a-z_]+$/.test(n)), `tools/list rend ${exposed.length} outils nommés browser_*`, exposed);
assert(undeclared.length === 0, 'aucun outil exposé sans déclaration (ajoute-le à COVERED, ou à EXCLUDED avec une raison)', undeclared);
assert(stale.length === 0, 'aucun outil déclaré qui n\'existe plus (retire-le de COVERED/EXCLUDED)', stale);
assert(overlap.length === 0, 'aucun outil à la fois couvert et exclu', overlap);
assert(Object.values(EXCLUDED).every((why) => typeof why === 'string' && why.trim().length > 8), 'chaque exclusion porte une raison écrite', EXCLUDED);
assert((await client.listTools()).every((t) => t.description && t.inputSchema), 'chaque outil a une description et un schéma d\'entrée');

// ───────────────────────── 1. lancement et navigation ─────────────────────────
console.log('\n=== launch / navigate / snapshot / read ===');
const launch = await call('browser_launch', { headless: true });
assert(launch?.status === 'ok' && launch.port > 0 && Array.isArray(launch.pages), 'browser_launch rend status ok, port et liste d\'onglets', launch);

const nav = await call('browser_navigate', { url: PAGE });
assert(typeof nav === 'string' && !isErr(nav) && nav.includes('Spectra smoke test page') && nav.includes('Submit'), 'browser_navigate rend l\'état de la page (titre, bouton)', String(nav).slice(0, 200));

const snap = await call('browser_snapshot', {});
assert(typeof snap === 'string' && snap.includes('Spectra smoke test') && /\[e\d+[ \]]/.test(snap), 'browser_snapshot (smart) : titre et refs', String(snap).slice(0, 200));
const snapFull = await call('browser_snapshot', { mode: 'full' });
assert(typeof snapFull === 'string' && snapFull.length >= snap.length && snapFull.includes('Trigger alert'), 'browser_snapshot mode=full est au moins aussi complet', String(snapFull).slice(0, 120));
const snapRead = await call('browser_snapshot', { mode: 'read' });
assert(typeof snapRead === 'string' && !isErr(snapRead) && snapRead.includes('Spectra smoke test'), 'browser_snapshot mode=read', String(snapRead).slice(0, 120));
const snapRefs = await call('browser_snapshot', { detail: 'refs_only', max_chars: 800 });
assert(typeof snapRefs === 'string' && !isErr(snapRefs) && /e\d+/.test(snapRefs), 'browser_snapshot detail=refs_only', String(snapRefs).slice(0, 120));
const snapMax = await call('browser_snapshot', { mode: 'full', max_chars: 500 });
assert(typeof snapMax === 'string' && snapMax.length < 1500, 'browser_snapshot max_chars borne la sortie', snapMax.length);
const formRef0 = await findRef('Submit', 'bouton');
const snapScoped = formRef0 ? await call('browser_snapshot', { root_ref: formRef0 }) : null;
assert(typeof snapScoped === 'string' && snapScoped.includes('Submit') && !snapScoped.includes('Trigger alert'), 'browser_snapshot root_ref limite au sous-arbre', String(snapScoped).slice(0, 160));

const readOut = await call('browser_read', {});
assert(typeof readOut === 'string' && !isErr(readOut) && readOut.includes('Spectra smoke test'), 'browser_read rend le texte lisible', String(readOut).slice(0, 160));
const readMore = await call('browser_read', { offset: 10, max_chars: 500 });
assert(typeof readMore === 'string' && !isErr(readMore), 'browser_read avec offset', String(readMore).slice(0, 100));

const found = await call('browser_find', { query: 'Trigger alert', role: 'bouton' });
assert(typeof found === 'string' && /^\[e\d+ button Trigger alert/.test(found), 'browser_find rend « [ref rôle nom] »', found);
const foundNone = await call('browser_find', { query: 'zzzintrouvablezzz' });
assert(typeof foundNone === 'string' && foundNone.includes('aucun résultat'), 'browser_find sans résultat le dit', foundNone);

const ctx = await call('browser_context', {});
assert(typeof ctx === 'string' && !isErr(ctx) && ctx.includes('Spectra smoke test page'), 'browser_context rend le titre de la page', String(ctx).slice(0, 160));

// ───────────────────────── 2. interactions ─────────────────────────
console.log('\n=== interactions ===');
const emailRef = await findRef('Email', 'champ');
const typed = emailRef ? await call('browser_type', { ref: emailRef, text: 'test@example.com' }) : 'ERR ref introuvable';
assert(typeof typed === 'string' && typed.startsWith('ok type'), 'browser_type', String(typed).slice(0, 120));
assert((await ev("document.getElementById('email').value")) === 'test@example.com', 'la saisie est dans le champ');

const countryRef = await findRef('liste', 'liste');
const selected = countryRef ? await call('browser_select_option', { ref: countryRef, value: 'fr' }) : 'ERR ref introuvable';
assert(typeof selected === 'string' && selected.startsWith('ok select'), 'browser_select_option', String(selected).slice(0, 120));
assert((await ev("document.getElementById('country').value")) === 'fr', 'l\'option France est choisie');

const submitRef = await findRef('Submit', 'bouton');
const submitted = submitRef ? await call('browser_click', { ref: submitRef }) : 'ERR ref introuvable';
assert(typeof submitted === 'string' && submitted.startsWith('ok click'), 'browser_click (Submit)', String(submitted).slice(0, 120));
assert((await ev("document.getElementById('formResult').textContent")) === 'submitted:test@example.com', 'le clic a soumis le formulaire avec la saisie');

const clickMeRef = await findRef('Click me', 'bouton');
const clickMe = clickMeRef ? await call('browser_click', { ref: clickMeRef, diff_only: true }) : 'ERR ref introuvable';
assert(typeof clickMe === 'string' && clickMe.startsWith('ok click') && clickMe.includes('clicked'), 'browser_click diff_only : le diff montre « clicked »', String(clickMe).slice(0, 200));

const hoverRef = await findRef('hover-here');
const hovered = hoverRef ? await call('browser_hover', { ref: hoverRef }) : 'ERR ref introuvable';
assert(typeof hovered === 'string' && hovered.startsWith('ok hover'), 'browser_hover', String(hovered).slice(0, 120));
assert((await ev("document.getElementById('hoverTarget').textContent")) === 'hovered', 'le survol a déclenché mouseenter');

const filled = await call('browser_fill_form', { fields: [{ ref: 'Email', value: 'autre@example.com' }, { ref: 'Message', value: 'Bonjour le monde' }] });
assert(typeof filled === 'string' && filled.startsWith('ok'), 'browser_fill_form par libellés', String(filled).slice(0, 160));
assert((await ev("document.getElementById('email').value")) === 'autre@example.com' && (await ev("document.getElementById('message').value")) === 'Bonjour le monde', 'les deux champs ont les bonnes valeurs');

const messageRef = await findRef('Message', 'champ');
await call('browser_press', { key: 'Escape' });
const pressed = messageRef ? await call('browser_press', { key: 'Tab', ref: messageRef }) : 'ERR ref introuvable';
assert(typeof pressed === 'string' && pressed.startsWith('ok press Tab'), 'browser_press avec focus', String(pressed).slice(0, 120));
const keys = await ev('window.__keys');
assert(keys.includes('Escape;') && keys.includes('Tab;'), 'la page a reçu Escape puis Tab', keys);

console.log('\n=== wait_for / screenshot ===');
const waited = await call('browser_wait_for', { text: 'clicked', timeout_ms: 2000 });
assert(typeof waited === 'string' && waited.startsWith('ok'), 'browser_wait_for texte présent', String(waited).slice(0, 100));
const waitedNo = await call('browser_wait_for', { text: 'texte-jamais-affiche', timeout_ms: 600 });
assert(typeof waitedNo === 'string' && waitedNo.startsWith('TIMEOUT'), 'browser_wait_for texte absent : TIMEOUT', String(waitedNo).slice(0, 100));

called.add('browser_screenshot');
const shotRes = (await client.send('tools/call', { name: 'browser_screenshot', arguments: { project: PROJECT } })).result;
const img = shotRes?.content?.find((c) => c.type === 'image');
assert(img && img.mimeType === 'image/jpeg' && img.data.length > 500, 'browser_screenshot rend une image JPEG', img && { mime: img.mimeType, len: img.data?.length });
assert(/^\d+x\d+$/.test(shotRes?.content?.find((c) => c.type === 'text')?.text ?? ''), 'browser_screenshot donne les dimensions « LxH »');
const shotElRes = (await client.send('tools/call', { name: 'browser_screenshot', arguments: { project: PROJECT, ref: clickMeRef, full_page: false } })).result;
assert(shotElRes?.content?.some((c) => c.type === 'image'), 'browser_screenshot d\'un élément (ref)');

console.log('\n=== dialogues JavaScript ===');
const dlg0 = await call('browser_dialog', { action: 'status' });
assert(dlg0?.schema === 'spectra.dialog/1' && !dlg0.pending && Array.isArray(dlg0.history), 'browser_dialog status sans dialogue : pending absent', dlg0);
const alertRef = await findRef('Trigger alert', 'bouton');
const t0 = Date.now();
const alertClick = alertRef ? await call('browser_click', { ref: alertRef }) : 'ERR ref introuvable';
assert(typeof alertClick === 'string' && alertClick.startsWith('ok click') && Date.now() - t0 < 5000, 'un alert() ne bloque pas le clic', String(alertClick).slice(0, 120));
const dlg1 = await call('browser_dialog', { action: 'status' });
assert(!dlg1?.pending && dlg1?.history?.some((h) => h.kind === 'alert' && h.resolution === 'accepted_auto'), 'l\'alert est journalisé (accepted_auto), rien en attente', dlg1);

console.log('\n=== console / réseau ===');
const consoleAll = await call('browser_console_messages', {});
assert(consoleAll?.schema === 'spectra.console/1' && consoleAll.messages.some((m) => m.text.includes('click event fired')), 'browser_console_messages (all) contient le console.log du clic', consoleAll?.messages?.map((m) => m.text));
const consoleErr = await call('browser_console_messages', { level: 'error' });
assert(consoleErr?.messages?.some((m) => m.text.includes('sample error for console test')) && consoleErr.messages.every((m) => m.level === 'error'), 'browser_console_messages level=error ne rend que les erreurs', consoleErr?.messages?.map((m) => `${m.level}:${m.text}`));
const consoleLater = await call('browser_console_messages', { since_ts: Date.now() + 60_000 });
assert(consoleLater?.messages?.length === 0, 'browser_console_messages since_ts futur : liste vide', consoleLater);

const fetchRef = await findRef('Fetch', 'bouton');
if (fetchRef) await call('browser_click', { ref: fetchRef });
await ev("fetch('/api/missing'); 'envoyé'");
await sleep(500);
assert((await ev("document.getElementById('fetchResult').textContent")) === '{"pong":true}', 'le fetch de la page a abouti');
const net = await call('browser_network_requests', {});
const localGroups = (net?.groups ?? []).filter((g) => g.domain.startsWith('127.0.0.1'));
assert(localGroups.length > 0 && localGroups.every((g) => g.count >= 1 && g.ids.length >= 1), 'browser_network_requests : groupes par domaine pour le serveur local', net);
const net4 = await call('browser_network_requests', { status_filter: '4xx' });
assert((net4?.groups ?? []).some((g) => g.domain.startsWith('127.0.0.1')) && (net4.groups ?? []).every((g) => g.status_bucket.startsWith('4')), 'browser_network_requests 4xx : seulement la 404 de /api/missing', net4);
let ping = null;
for (const g of localGroups) {
  for (const id of g.ids) {
    const d = await call('browser_network_request_detail', { request_id: id });
    if (d?.url?.endsWith('/api/ping')) ping = d;
  }
}
assert(ping && ping.method === 'GET' && ping.status === 200, 'browser_network_request_detail : GET /api/ping 200', ping);
const noDetail = await call('browser_network_request_detail', { request_id: 'inexistant-0' });
assert(noDetail?.error?.includes('inconnu'), 'browser_network_request_detail : id inconnu signalé', noDetail);

console.log('\n=== evaluate / audit ===');
assert((await call('browser_evaluate', { expression: '1 + 1' })) === 2, 'browser_evaluate : nombre');
assert((await call('browser_evaluate', { expression: 'document.title' })) === 'Spectra smoke test page', 'browser_evaluate : chaîne brute');
const evObj = await call('browser_evaluate', { expression: '({a: 1, b: [2, 3]})' });
assert(evObj?.a === 1 && evObj?.b?.[1] === 3, 'browser_evaluate : objet JSON', evObj);
const evThrow = await call('browser_evaluate', { expression: "(() => { throw new Error('boum-test'); })()" });
assert(typeof evThrow === 'string' && evThrow.startsWith('ERR') && evThrow.includes('boum-test'), 'browser_evaluate : une exception est rapportée', evThrow);
const audit = await call('browser_audit', {});
assert(typeof audit === 'string' && audit.startsWith('audit ') && /a11y \d+\/100/.test(audit), 'browser_audit : note a11y /100', String(audit).slice(0, 200));
const auditPerf = await call('browser_audit', { a11y: false });
assert(typeof auditPerf === 'string' && auditPerf.startsWith('audit ') && !/a11y \d+\/100/.test(auditPerf), 'browser_audit a11y=false : sans note d\'accessibilité', String(auditPerf).slice(0, 200));

console.log('\n=== upload / storage / drag / act_sequence ===');
await call('browser_navigate', { url: PAGE });
const fullSnap = String(await call('browser_snapshot', { detail: 'full' }));
const refInLine = (needle, role) => fullSnap.split('\n').find((l) => l.toLowerCase().includes(needle.toLowerCase()) && (!role || l.includes(role)))?.match(/\[(e\d+)[ \]]/)?.[1] ?? null;
const fileRef = refInLine('choisir un fichier') ?? refInLine('choose file');
const uploaded = fileRef ? await call('browser_file_upload', { ref: fileRef, paths: [UPLOAD_FIXTURE] }) : 'ERR ref introuvable';
assert(typeof uploaded === 'string' && uploaded.startsWith('ok upload'), 'browser_file_upload', String(uploaded).slice(0, 120));
assert((await ev("document.getElementById('fileResult').textContent")) === 'upload-sample.txt', 'la page a reçu le fichier');

await ev("localStorage.setItem('smoke','1')");
const exported = await call('browser_storage_state', { action: 'export' });
assert(Array.isArray(exported?.cookies) && exported?.origins?.[0]?.local_storage?.smoke === '1', 'browser_storage_state export : localStorage', exported);
await ev('localStorage.clear()');
const imported = await call('browser_storage_state', { action: 'import', state: exported });
assert(imported?.web_storage_applied === true, 'browser_storage_state import', imported);
assert((await ev("localStorage.getItem('smoke')")) === '1', 'le stockage importé est revenu dans la page');
const badState = await call('browser_storage_state', { action: 'importe' });
assert(typeof badState === 'string' && badState.startsWith('ERR'), 'browser_storage_state : action inconnue refusée', badState);

const itemOne = await findRef('One');
const itemThree = await findRef('Three');
const dragged = itemOne && itemThree ? await call('browser_drag', { from_ref: itemOne, to_ref: itemThree }) : 'ERR refs introuvables';
assert(typeof dragged === 'string' && !isErr(dragged), 'browser_drag', String(dragged).slice(0, 120));
assert((await ev("document.getElementById('dropResult').textContent")).startsWith('dropped item-1 onto item-3'), 'la page a vu le glisser-déposer');

const fullSnap2 = String(await call('browser_snapshot', { detail: 'full' }));
const refInLine2 = (needle, role) => { const m = [...fullSnap2.matchAll(/\[(e\d+) (\w+)([^\]]*)\]/g)].find((x) => (!role || x[2] === role) && (!needle || x[3].includes(needle))); return m?.[1] ?? null; };
const emailRef2 = refInLine2('Email', 'textbox');
const countryRef2 = refInLine2('', 'combobox');
const seq = await call('browser_act_sequence', {
  actions: [
    { op: 'type', ref: emailRef2 ?? 'e0', value: 'seq@example.com', label: 'saisie' },
    { op: 'select_option', ref: countryRef2 ?? 'e0', value: 'be', label: 'pays' },
    { op: 'click', ref: 'e999999', value: '', label: 'ref-absente', on_error: 'skip_and_continue' },
  ],
});
assert(typeof seq === 'string' && seq.startsWith('ok 3 étapes') && seq.includes('ignorées: ref-absente'), 'browser_act_sequence : 3 étapes dont une ignorée', String(seq).slice(0, 200));
assert((await ev("document.getElementById('email').value")) === 'seq@example.com' && (await ev("document.getElementById('country').value")) === 'be', 'la séquence a rempli le champ et la liste');
const seqStop = await call('browser_act_sequence', { actions: [{ op: 'click', ref: 'e999999', label: 'ref-absente' }, { op: 'press', ref: '', value: 'Escape' }] });
assert(typeof seqStop === 'string' && seqStop.startsWith('ERR étape 0 bloquée'), 'browser_act_sequence s\'arrête à la première erreur', String(seqStop).slice(0, 160));

console.log('\n=== scroll ===');
const scrollY0 = Number(await ev('window.scrollY'));
const scrolled = await call('browser_scroll', { direction: 'bottom' });
assert(typeof scrolled === 'string' && scrolled.startsWith('ok scroll'), 'browser_scroll bottom', scrolled);
assert(Number(await ev('window.scrollY')) > scrollY0 + 500, 'la page a défilé vers le bas');
await call('browser_scroll', { direction: 'top' });
assert(Number(await ev('window.scrollY')) === 0, 'browser_scroll top remonte en haut');
const bottomRef = await findRef('tout en bas');
const scrolledRef = bottomRef ? await call('browser_scroll', { ref: bottomRef }) : 'ERR ref introuvable';
assert(typeof scrolledRef === 'string' && scrolledRef.startsWith('ok scroll') && Number(await ev('window.scrollY')) > 500, 'browser_scroll vers une ref', scrolledRef);
await call('browser_scroll', { direction: 'up', amount: 100000 });

// ───────────────────────── 3. onglets ─────────────────────────
console.log('\n=== onglets ===');
const before = await tabs();
const activeBefore = before.find((t) => t.active);
const tabNew = await call('browser_tabs', { action: 'new', url: 'about:blank' });
const newId = String(tabNew).match(/^ok ouvert (\S+)/m)?.[1];
assert(!!newId, 'browser_tabs new : « ok ouvert <id> »', String(tabNew).slice(0, 160));
const afterNew = await tabs();
assert(afterNew.length === before.length + 1 && afterNew.some((t) => t.id === newId), 'browser_tabs list voit le nouvel onglet', afterNew);
if (activeBefore) {
  const sel = await call('browser_tabs', { action: 'select', page_id: activeBefore.id });
  assert(String(sel).startsWith('ok sélectionné'), 'browser_tabs select', String(sel).slice(0, 100));
  assert((await tabs()).find((t) => t.active)?.id === activeBefore.id, 'l\'onglet sélectionné est devenu actif');
}
const tabClosed = newId ? await call('browser_tabs', { action: 'close', page_id: newId }) : 'ERR';
assert(String(tabClosed).startsWith('ok fermé') && !(await tabs()).some((t) => t.id === newId), 'browser_tabs close', String(tabClosed).slice(0, 100));
const tabClean = await call('browser_tabs', { action: 'clean' });
assert(/onglet\(s\) fermé\(s\)/.test(String(tabClean)), 'browser_tabs clean', String(tabClean).slice(0, 100));
const tabNoId = await call('browser_tabs', { action: 'close' });
assert(typeof tabNoId === 'string' && tabNoId.startsWith('ERR') && tabNoId.includes('page_id'), 'browser_tabs close sans page_id refusé', tabNoId);

// ───────────────────────── 4. page de preuve : source, visuel, recettes, preuves, HMR ─────────────────────────
console.log('\n=== navigation : back / forward / reload ===');
const navProve = await call('browser_navigate', { url: PROVE_URL, wait_until: 'networkidle' });
assert(typeof navProve === 'string' && navProve.includes('Page preuve') && navProve.includes('Valider'), 'browser_navigate vers /prove (wait_until=networkidle)', String(navProve).slice(0, 160));
const navBack = await call('browser_navigate', { url: 'back' });
assert(typeof navBack === 'string' && navBack.includes('Spectra smoke test page'), 'browser_navigate back', String(navBack).slice(0, 120));
const navFwd = await call('browser_navigate', { url: 'forward' });
assert(typeof navFwd === 'string' && navFwd.includes('Page preuve'), 'browser_navigate forward', String(navFwd).slice(0, 120));
const navReload = await call('browser_navigate', { url: 'reload' });
assert(typeof navReload === 'string' && navReload.includes('Page preuve') && !isErr(navReload), 'browser_navigate reload', String(navReload).slice(0, 120));

console.log('\n=== source ===');
const valRef = await findRef('Valider', 'bouton');
const source = valRef ? await call('browser_source', { ref: valRef }) : 'ERR ref introuvable';
assert(typeof source === 'string' && !isErr(source) && source.includes('Valider') && source.includes('Cortex'), 'browser_source décrit l\'élément et la réponse Cortex', String(source).slice(0, 240));
const sourceText = await call('browser_source', { text: 'Valider' });
assert(typeof sourceText === 'string' && sourceText.includes('Valider') && !isErr(sourceText), 'browser_source par texte', String(sourceText).slice(0, 160));
const sourceNone = await call('browser_source', {});
assert(typeof sourceNone === 'string' && sourceNone.startsWith('ERR'), 'browser_source sans ref ni texte refusé', sourceNone);

console.log('\n=== régression visuelle ===');
const vBase = await call('browser_visual', { action: 'baseline', name: 'vis' });
assert(typeof vBase === 'string' && vBase.startsWith('ok référence « vis »'), 'browser_visual baseline', vBase);
const vCmp = await call('browser_visual', { name: 'vis' });
assert(typeof vCmp === 'string' && vCmp.startsWith('= identique'), 'browser_visual compare : identique sur la même page', vCmp);
const vList = await call('browser_visual', { action: 'list' });
assert(typeof vList === 'string' && vList.includes('vis'), 'browser_visual list', vList);
await call('browser_click', { ref: valRef });
const vDiff = await call('browser_visual', { name: 'vis', tolerance: 5 });
assert(typeof vDiff === 'string' && !isErr(vDiff) && (vDiff.startsWith('≠') || vDiff.startsWith('= identique')), 'browser_visual compare après changement : verdict textuel', vDiff);
const vAccept = await call('browser_visual', { action: 'accept', name: 'vis' });
assert(typeof vAccept === 'string' && vAccept.startsWith('ok référence'), 'browser_visual accept', vAccept);
await call('browser_navigate', { url: 'reload' });

console.log('\n=== recettes : .mjs, enregistrement, rejeu, suite, budget ===');
const mjs = await call('browser_run_recipe', { recipe: 'ping', args: { hello: 'world' } });
const mjsOut = mjs?.result ?? mjs;
assert(mjsOut?.ok === true && mjsOut?.echoed?.hello === 'world', 'browser_run_recipe (.mjs) renvoie la valeur de la recette', mjs);
const mjsBad = await call('browser_run_recipe', { recipe: 'absente' });
assert(typeof mjsBad === 'string' && mjsBad.startsWith('ERR'), 'browser_run_recipe : recette absente refusée', String(mjsBad).slice(0, 120));

const rList = await call('browser_recipe', { action: 'list' });
assert(typeof rList === 'string' && rList.includes('p — 2 étape(s)') && rList.includes('echec'), 'browser_recipe list', rList);
const rShow = await call('browser_recipe', { action: 'show', name: 'p' });
assert(typeof rShow === 'string' && rShow.includes('Valider') && rShow.includes('départ:'), 'browser_recipe show', rShow);
await call('browser_navigate', { url: PROVE_URL });
const rRec = await call('browser_recipe', { action: 'record', name: 'rec1', description: 'parcours enregistré' });
assert(typeof rRec === 'string' && rRec.startsWith('ok enregistrement « rec1 » démarré'), 'browser_recipe record', rRec);
const recBtn = await findRef('Valider', 'bouton');
await call('browser_click', { ref: recBtn });
const rExp = await call('browser_recipe', { action: 'expect', text: 'Bonjour' });
assert(typeof rExp === 'string' && rExp.startsWith('ok vérification « Bonjour »'), 'browser_recipe expect', rExp);
const rStop = await call('browser_recipe', { action: 'stop' });
assert(typeof rStop === 'string' && rStop.startsWith('ok recette enregistrée') && existsSync(path.join(RECIPES, 'rec1.json')), 'browser_recipe stop écrit .spectra/recipes/rec1.json', String(rStop).slice(0, 200));
const rRun = await call('browser_recipe', { action: 'run', name: 'rec1' });
assert(typeof rRun === 'string' && rRun.startsWith('ok « rec1 »'), 'browser_recipe run rejoue la recette enregistrée', String(rRun).slice(0, 240));
const rRunFail = await call('browser_recipe', { action: 'run', name: 'echec' });
assert(typeof rRunFail === 'string' && rRunFail.startsWith('ÉCHEC « echec »') && rRunFail.includes('texte attendu absent'), 'browser_recipe run : l\'échec dit l\'étape et la cause', String(rRunFail).slice(0, 240));
const rStopNone = await call('browser_recipe', { action: 'stop' });
assert(typeof rStopNone === 'string' && rStopNone.startsWith('ERR pas d\'enregistrement'), 'browser_recipe stop sans enregistrement refusé', rStopNone);

const suite = await call('browser_suite', { names: ['rec1', 'p'], parallel: 2 });
assert(typeof suite === 'string' && suite.startsWith('suite : 2 recette(s)') && suite.includes('2 ok, 0 échec'), 'browser_suite : 2 recettes en parallèle, toutes ok', String(suite).slice(0, 300));
const suiteFail = await call('browser_suite', { names: ['p', 'echec'], parallel: 2, keep_failed: 0 });
assert(typeof suiteFail === 'string' && suiteFail.includes('1 ok, 1 échec') && suiteFail.includes('✗'), 'browser_suite : un échec détaillé', String(suiteFail).slice(0, 300));
const suiteNone = await call('browser_suite', { names: ['recette-inexistante'] });
assert(typeof suiteNone === 'string' && suiteNone.includes('✗ recette-inexistante'), 'browser_suite : recette inconnue en échec', String(suiteNone).slice(0, 200));

const rDel = await call('browser_recipe', { action: 'delete', name: 'rec1' });
assert(typeof rDel === 'string' && rDel.startsWith('ok recette « rec1 » supprimée') && !existsSync(path.join(RECIPES, 'rec1.json')), 'browser_recipe delete', rDel);
const rList2 = await call('browser_recipe', { action: 'list' });
assert(typeof rList2 === 'string' && !rList2.includes('rec1'), 'rec1 a disparu de la liste', rList2);

const bSet = await call('browser_budget', { action: 'set', max_tokens: 50000 });
assert(typeof bSet === 'string' && bSet.startsWith('ok limite 50000 jetons'), 'browser_budget set', bSet);
const bStat = await call('browser_budget', {});
assert(typeof bStat === 'string' && bStat.includes('budget:') && bStat.includes('50') && /jetons/.test(bStat), 'browser_budget status', bStat);
const bBad = await call('browser_budget', { action: 'set', max_tokens: 10 });
assert(typeof bBad === 'string' && bBad.startsWith('ERR'), 'browser_budget set < 200 refusé', bBad);
const bOff = await call('browser_budget', { action: 'off' });
assert(typeof bOff === 'string' && bOff.startsWith('ok sans limite'), 'browser_budget off', bOff);
const bReset = await call('browser_budget', { action: 'reset' });
assert(typeof bReset === 'string' && bReset.startsWith('ok compteurs remis à zéro'), 'browser_budget reset', bReset);

console.log('\n=== preuves (browser_prove) ===');
const prove = await call('browser_prove', { name: 'p', label: 'smoke-proof' });
assert(prove?.schema === 'spectra.proof/1' && prove.result === 'pass' && /^([2-9])\/\1$/.test(prove.steps), 'browser_prove : pass, toutes les étapes faites', prove);
assert(prove?.dir && existsSync(path.join(prove.dir, 'proof.json')), 'proof.json existe dans le dossier rendu', prove?.dir);
let proof = null;
try { proof = JSON.parse(readFileSync(path.join(prove.dir, 'proof.json'), 'utf8')); } catch {}
assert(proof?.schema === 'spectra.proof/1' && proof.result === 'pass' && proof.recipe === 'p' && Array.isArray(proof.steps) && proof.steps.length >= 2 && proof.steps_done === proof.steps_total, 'proof.json : schéma spectra.proof/1, toutes les étapes faites', proof && { schema: proof.schema, result: proof.result, steps: proof.steps?.length });
const shots = (proof?.steps ?? []).flatMap((s) => [s.before, s.after]).filter(Boolean);
assert(shots.length > 0 && shots.every((f) => f.endsWith('.jpg') && existsSync(path.join(prove.dir, f))), 'les captures avant/après (.jpg) existent', shots);
assert(proof?.final_screenshot?.endsWith('.jpg') && existsSync(path.join(prove.dir, proof.final_screenshot)), 'capture finale présente', proof?.final_screenshot);
assert(Array.isArray(proof?.console_errors) && proof.console_errors.length === 0 && Array.isArray(proof?.failed_requests), 'proof.json : aucune erreur console, requêtes en échec listées');
const proveFail = await call('browser_prove', { name: 'echec', label: 'smoke-proof-echec' });
assert(proveFail?.result === 'fail' && typeof proveFail.failure === 'string' && proveFail.failure.length > 0, 'browser_prove : une recette en échec rend result=fail et la cause', proveFail);
assert(proveFail?.dir && existsSync(path.join(proveFail.dir, 'proof.json')), 'preuve écrite aussi pour un échec');
const proveBad = await call('browser_prove', { name: 'recette-absente' });
assert(typeof proveBad === 'string' && proveBad.startsWith('ERR'), 'browser_prove : recette absente refusée', String(proveBad).slice(0, 120));

console.log('\n=== rechargement à chaud (browser_hmr) ===');
const hmr = await call('browser_hmr', { timeout_ms: 300 });
assert(hmr?.schema === 'spectra.hmr/1' && hmr.result === 'no-hmr' && Array.isArray(hmr.events) && hmr.events.length === 0, 'browser_hmr sur une page sans HMR : no-hmr', hmr);

console.log('\n=== revue de design ===');
assert(existsSync(DESIGN_PROFILE), 'le profil d\'exemple docs/design-profile.example.json existe', DESIGN_PROFILE);
const design = await call('browser_design_review', { profile: DESIGN_PROFILE, widths: [390, 1280], themes: ['light'], screenshots: false });
const reportPath = String(design).match(/rapport JSON : (.+?)\s*$/m)?.[1];
assert(typeof design === 'string' && !isErr(design) && design.includes('Revue de design') && !!reportPath, 'browser_design_review : texte et ligne « rapport JSON : »', String(design).slice(0, 200));
let review = null;
try { review = JSON.parse(readFileSync(reportPath, 'utf8')); } catch {}
assert(review?.schema === 'spectra.design-review/1' && Array.isArray(review.findings) && typeof review.summary?.total === 'number', 'review.json : schéma spectra.design-review/1, constats, résumé', review && { schema: review.schema, summary: review.summary });
assert(Array.isArray(review?.conditions) && review.conditions.length === 2, 'une condition par largeur demandée (390 et 1280, clair)', review?.conditions?.length);
const designBad = await call('browser_design_review', { profile: path.join(PROJECT, 'profil-absent.json') });
assert(typeof designBad === 'string' && designBad.startsWith('ERR'), 'browser_design_review : profil absent refusé', String(designBad).slice(0, 120));

console.log('\n=== rendu avec JavaScript (browser_render) ===');
const render = await call('browser_render', { url: `${app.url}/spa`, json_responses: true, timeout_s: 20 });
assert(render?.schema === 'spectra.render/1' && render.status === 200 && render.title === 'Rendu JS' && render.html_bytes > 0, 'browser_render : schéma, statut 200, titre, html_bytes > 0', render);
assert(String(render?.text_excerpt).includes('rendu-js-true'), 'le JavaScript de la page a été exécuté avant le rendu', render?.text_excerpt);
assert(render?.file && existsSync(render.file), 'le fichier de rendu est écrit sous .spectra/render', render?.file);
let rendered = null;
try { rendered = JSON.parse(readFileSync(render.file, 'utf8')); } catch {}
assert(rendered?.schema === 'spectra.render/1' && rendered.html.includes('rendu-js-true') && Array.isArray(rendered.responses), 'fichier de rendu : schéma spectra.render/1, HTML final', rendered && { schema: rendered.schema, html: rendered.html?.length });
assert(rendered?.responses?.some((r) => r.url.endsWith('/api/ping') && r.body.includes('pong')), 'json_responses : la réponse fetch /api/ping est enregistrée', rendered?.responses);
const renderRefused = await call('browser_render', { url: 'http://10.0.0.1/' });
assert(typeof renderRefused === 'string' && renderRefused.startsWith('ERR rendu refusé'), 'browser_render refuse une URL non autorisée (10.0.0.1)', renderRefused);
const renderFile = await call('browser_render', { url: 'file:///C:/Windows/win.ini' });
assert(typeof renderFile === 'string' && renderFile.startsWith('ERR rendu refusé'), 'browser_render refuse file:', renderFile);

// ───────────────────────── 5. rapport, sessions d'agent ─────────────────────────
console.log('\n=== report ===');
const report = await call('browser_report', {});
assert(report?.summary?.navigations >= 3 && report.summary.actions_ok >= 3 && report.summary.dialogs >= 1 && Array.isArray(report.events), 'browser_report : navigations, actions, dialogue alert()', report?.summary);
const reportLater = await call('browser_report', { since_ts: Date.now() + 60_000 });
assert(reportLater?.summary?.navigations === 0 && reportLater.events.length === 0, 'browser_report since_ts futur : vide', reportLater?.summary);

console.log('\n=== sessions d\'agent (session=<id>) ===');
const SESSION = 'smoke-agent';
const aLaunch = await call('browser_launch', { headless: true, session: SESSION });
assert(aLaunch?.status === 'ok' && aLaunch.session === SESSION, 'browser_launch session=<id>', aLaunch);
const aNav = await call('browser_navigate', { url: PROVE_URL, session: SESSION });
assert(typeof aNav === 'string' && aNav.includes('Page preuve'), 'navigate avec session', String(aNav).slice(0, 100));
const aTabs = await call('browser_tabs', { action: 'list', session: SESSION });
assert(String(aTabs).includes('Page preuve'), 'browser_tabs avec session : l\'agent voit son onglet', aTabs);
const aEv = await call('browser_evaluate', { expression: 'document.title', session: SESSION });
assert(aEv === 'Page preuve', 'browser_evaluate avec session', aEv);
const sList = await call('browser_sessions', { action: 'list' });
const mine = sList?.active_sessions?.find((s) => s.project === PROJECT);
assert(!!mine && JSON.stringify(mine).includes(SESSION) &&typeof sList.max_sessions === 'number', 'browser_sessions list : le projet et l\'agent apparaissent', sList);
const sEndBad = await call('browser_sessions', { action: 'end' });
assert(typeof sEndBad === 'string' && sEndBad.startsWith('ERR') && sEndBad.includes('session'), 'browser_sessions end sans session refusé', sEndBad);
const sEnd = await call('browser_sessions', { action: 'end', session: SESSION });
assert(sEnd?.ended === SESSION && sEnd.tabs_closed >= 1, 'browser_sessions end ferme les onglets de l\'agent', sEnd);
const aAfter = await call('browser_sessions', { action: 'list' });
assert(!JSON.stringify(aAfter).includes(`"${SESSION}"`), 'la session terminée n\'apparaît plus', aAfter);
const sGc = await call('browser_sessions', { action: 'gc' });
assert(typeof sGc?.agents_closed === 'number' && typeof sGc.orphan_tabs_closed === 'number', 'browser_sessions gc', sGc);

// ───────────────────────── 6. arrêt propre ─────────────────────────
console.log('\n=== arrêt propre (close, close_all) ===');
const closeUnknown = await call('browser_sessions', { action: 'close', project: 'projet-sans-session' });
assert(typeof closeUnknown === 'string' && closeUnknown.startsWith('ERR') && closeUnknown.includes('aucune session active'), 'browser_sessions close : projet inconnu refusé', closeUnknown);
const closeMain = await call('browser_sessions', { action: 'close', project: PROJECT });
assert(closeMain?.closed === PROJECT, 'browser_sessions close ferme le projet', closeMain);
const afterClose = await call('browser_sessions', { action: 'list' }, { withProject: false });
assert(!(afterClose?.active_sessions ?? []).some((s) => s.project === PROJECT), 'le projet fermé n\'est plus listé', afterClose);
const closeAll = await call('browser_sessions', { action: 'close_all' });
assert(Array.isArray(closeAll?.closed) && closeAll.count === closeAll.closed.length, 'browser_sessions close_all', closeAll);

// ───────────────────────── 7. contrat final ─────────────────────────
console.log('\n=== contrat : chaque outil déclaré a été appelé ===');
const notCalled = COVERED.filter((n) => !called.has(n));
assert(notCalled.length === 0, 'tous les outils de COVERED ont été appelés au moins une fois', notCalled);

client.close();
app.server.close();
clearTimeout(watchdog);
console.log(`\n${failureCount() === 0 ? 'TOUS LES TESTS PASSENT' : `${failureCount()} ÉCHEC(S)`}`);
process.exit(failureCount() === 0 ? 0 : 1);
