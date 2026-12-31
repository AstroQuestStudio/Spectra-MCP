// Image Docker, de bout en bout, dans la configuration durcie de docs/CONTAINER.md : non root, racine en lecture
// seule, aucune capacité, seccomp, bac à sable de Chrome ACTIF.
// Usage : docker build -t spectra . && node tests/container.mjs [image]
import { execFile } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { assert, failureCount, REPO_ROOT, serve, sleep, startClient } from './lib/mcp.mjs';

const IMAGE = process.argv[2] || 'spectra';
const docker = (...a) => promisify(execFile)('docker', a, { timeout: 60000 }).then((r) => r.stdout.trim(), (e) => { throw new Error(`docker ${a.join(' ')}\n${e.stdout}\n${e.stderr}`); });
const id = `spectra-test-${process.pid}`, volume = `${id}-data`;
const work = mkdtempSync(path.join(tmpdir(), 'spectra-ct-'));
chmodSync(work, 0o755); // mkdtemp crée en 0700 : illisible pour l'uid 10001 du conteneur
mkdirSync(path.join(work, '.spectra', 'recipes'), { recursive: true });
writeFileSync(path.join(work, '.spectra', 'recipes', 'titre.mjs'), 'export default async function(ctx){ return { ok: true, node: process.version }; }\n');

const app = await serve((req, res) => { res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Set-Cookie': 'vu=1; Max-Age=86400' }); res.end(`<title>Hôte</title><p>cookie=${req.headers.cookie || 'aucun'} ${'contenu '.repeat(40)}</p>`); }, '0.0.0.0');
const url = `http://host.docker.internal:${app.port}/`;
const flags = (name, extra = []) => ['run', '-i', '--rm', '--name', name, '--read-only', '--tmpfs', '/tmp', '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges',
  '--security-opt', `seccomp=${path.join(REPO_ROOT, 'docker', 'seccomp-chrome.json')}`, '--add-host', 'host.docker.internal:host-gateway',
  '-e', `SPECTRA_ALLOW_HOSTS=host.docker.internal:${app.port}`, '-v', `${work}:/work:ro`, ...extra, IMAGE];
const start = async (name, extra) => { const c = startClient({ project: '/work', command: ['docker', ...flags(name, extra)] }); await c.init(); return c; };
const running = async (name) => (await docker('ps', '-q', '--filter', `name=^${name}$`)) !== '';
const gone = async (name, ms = 8000) => { for (const end = Date.now() + ms; Date.now() < end; await sleep(150)) if (!(await running(name))) return true; return false; };

async function hardened() {
  const d = JSON.parse(await docker(...flags(`${id}-doctor`), 'doctor'));
  assert(d.ok && d.sandbox && d.data_dir.writable, `doctor : ${d.chrome.product}, bac à sable actif, prêt en ${d.chrome.ready_ms} ms`, d);
  assert(Number(d.node?.slice(1).split('.')[0]) >= 22, `Node ${d.node} pour les recettes`);
}
async function browse() {
  const name = `${id}-a`, c = await start(name);
  const l = await c.callTool('browser_launch', {});
  assert(l.status === 'ok' && l.headless === true, 'lancement sans fenêtre par défaut', l);
  assert(String(await c.callTool('browser_navigate', { url })).includes('contenu'), 'navigation vers un hôte autorisé');
  assert(String(await c.callTool('browser_navigate', { url: 'http://169.254.169.254/' })).startsWith('ERR'), 'métadonnées cloud refusées');
  const r = await c.callTool('browser_run_recipe', { recipe: 'titre' });
  assert(JSON.stringify(r).includes('"ok":true'), 'recette .mjs exécutée', r);
  assert((await docker('exec', name, 'id', '-u')) !== '0', 'le serveur ne tourne pas en root');
  assert((await docker('port', name)) === '', 'aucun port publié');
  // Preuve directe, dans /proc : un moteur de rendu a son propre espace d'utilisateurs et un filtre seccomp en plus.
  const probe = await docker('exec', name, 'sh', '-c', 'for p in /proc/[0-9]*; do if tr "\\0" " " < $p/cmdline 2>/dev/null | grep -q -- "--type=renderer"; then echo "$(readlink $p/ns/user) $(readlink /proc/1/ns/user) $(grep Seccomp_filters $p/status | tr -dc 0-9)"; break; fi; done');
  const [render, init, filters] = probe.split(' ');
  assert((!render || render !== init) && !probe.includes('--no-sandbox') && probe !== '', `moteur de rendu isolé (${filters} filtres seccomp)`, probe);
  const t = Date.now();
  await docker('stop', '-t', '8', name);
  assert((await gone(name)) && Date.now() - t < 5000, `docker stop : arrêt propre (${Date.now() - t} ms)`);
}
async function clientLeaves() {
  const name = `${id}-b`, c = await start(name);
  await c.callTool('browser_launch', {});
  c.proc.stdin.end();
  assert(await gone(name), 'client parti (stdin fermé) : le conteneur s\'arrête seul');
}
async function headed() {
  const name = `${id}-c`, c = await start(name, ['-e', 'SPECTRA_HEADED=1']);
  const l = await c.callTool('browser_launch', {});
  await c.callTool('browser_navigate', { url });
  const ua = String(await c.callTool('browser_evaluate', { expression: 'navigator.userAgent' }));
  assert(l.headless === false && ua.includes('Chrome/') && !ua.includes('Headless'), 'SPECTRA_HEADED=1 : vraie fenêtre sur écran virtuel', { l, ua });
  c.close(); await gone(name);
}
async function crashAndReuse() {
  await docker('volume', 'create', volume);
  const vol = ['-v', `${volume}:/data`], n1 = `${id}-d`, n2 = `${id}-e`;
  const a = await start(n1, vol);
  await a.callTool('browser_navigate', { url });
  await sleep(1000);
  await docker('kill', n1); await gone(n1);
  const b = await start(n2, vol); // autre nom de machine, mêmes PID : verrous périmés dans le volume
  const l = await b.callTool('browser_launch', {});
  assert(l.status === 'ok' && !l.attached_existing, 'volume d\'un conteneur tué : relance sans intervention', l);
  await b.callTool('browser_navigate', { url });
  await docker('stop', '-t', '8', n2); await gone(n2);
  const n3 = `${id}-f`, c = await start(n3, vol);
  const out = String(await c.callTool('browser_navigate', { url }));
  assert(out.includes('vu=1'), 'après un arrêt propre, la session (cookies) est conservée dans le volume', out.slice(0, 200));
  c.close(); await gone(n3);
}

const jobs = await Promise.allSettled([hardened(), browse(), clientLeaves(), headed(), crashAndReuse()]);
for (const j of jobs) if (j.status === 'rejected') assert(false, 'scénario interrompu', String(j.reason).slice(0, 1500));
// ménage : uniquement ce que ce test a créé (préfixe unique)
for (const n of (await docker('ps', '-aq', '--filter', `name=^${id}`)).split('\n').filter(Boolean)) await docker('rm', '-f', n).catch(() => {});
await docker('volume', 'rm', '-f', volume).catch(() => {});
rmSync(work, { recursive: true, force: true });
app.server.close();
console.log(`\n${failureCount() === 0 ? 'OK' : 'ÉCHECS : ' + failureCount()}`);
process.exit(failureCount() === 0 ? 0 : 1);
