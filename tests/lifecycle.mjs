// Cycle de vie de Chrome : démarrage sans écran, port occupé, arrêt réel, arrêts brutaux, PID recyclés.
// Chaque cas reproduit une panne constatée sous Linux ou en conteneur.
// Usage : node tests/lifecycle.mjs   (SPECTRA_EXE pour cibler un binaire)
import { execFile, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readlinkSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { assert, checkExe, EXE, failureCount, sleep, startClient } from './lib/mcp.mjs';

checkExe();
const WIN = process.platform === 'win32', LINUX = process.platform === 'linux';
const home = mkdtempSync(path.join(tmpdir(), 'spectra-life-'));
const env = { LOCALAPPDATA: home, XDG_DATA_HOME: home, SPECTRA_PREWARM: '0', SPECTRA_FOCUS: '0' };
const sha = (p) => createHash('sha256').update(p).digest();
const derived = (p) => 9222 + (sha(p).readUInt32BE(0) % 78);
const answers = (port) => fetch(`http://127.0.0.1:${port}/json/version`).then((r) => r.ok, () => false);
const until = async (fn, ms = 6000) => { const end = Date.now() + ms; while (Date.now() < end) { if (await fn()) return true; await sleep(100); } return false; };
const start = async (project, extra = {}) => { const c = startClient({ project, env: { ...env, ...extra } }); await c.init(); return c; };

if (LINUX) {
  console.log('=== machine sans écran ===');
  const c = await start('life-nodisplay', { DISPLAY: '', WAYLAND_DISPLAY: '' });
  const t = Date.now();
  const l = await c.callTool('browser_launch', {}); // fenêtre demandée (défaut), impossible ici
  assert(l.status === 'ok' && l.headless === true, `repli sans fenêtre (${Date.now() - t} ms)`, l);
  await c.callTool('browser_sessions', { action: 'close_all' });
  assert(await until(async () => !(await answers(l.port))), 'close_all : Chrome est vraiment arrêté');
  c.close();
}
if (!WIN) {
  console.log('\n=== Chrome qui meurt au lancement ===');
  const c = await start('life-broken', { SPECTRA_CHROME_PATH: LINUX ? '/bin/false' : '/usr/bin/false' });
  const t = Date.now();
  const r = String(await c.callTool('browser_launch', { headless: true }));
  assert(r.startsWith('ERR') && r.includes('arrêté dès le lancement') && Date.now() - t < 4000, `erreur immédiate et explicite (${Date.now() - t} ms, 20 s avant)`, r.slice(0, 200));
  c.close();
}

console.log('\n=== port déjà occupé par un autre programme ===');
{
  const project = 'life-port';
  const squatter = createServer(() => {});
  await new Promise((r, j) => squatter.on('error', j).listen(derived(project), '127.0.0.1', r));
  const a = await start(project), l = await a.callTool('browser_launch', { headless: true });
  assert(l.status === 'ok' && l.port !== derived(project), 'Chrome démarre sur un autre port', l);
  const b = await start(project), m = await b.callTool('browser_launch', { headless: true });
  assert(m.attached_existing === true && m.port === l.port, 'un second agent retrouve le même Chrome', m);
  await b.callTool('browser_sessions', { action: 'close_all' });
  assert(await answers(l.port), 'le départ d\'un agent ne ferme pas le Chrome de l\'autre');
  await a.callTool('browser_sessions', { action: 'close_all' });
  assert(await until(async () => !(await answers(l.port))), 'le dernier agent parti, Chrome est arrêté');
  a.close(); b.close(); squatter.close();
}

console.log('\n=== deux projets qui dérivent le même port, lancés ensemble ===');
{
  const p1 = 'life-twin-0';
  let i = 1; while (derived(`life-twin-${i}`) !== derived(p1)) i++;
  const [a, b] = await Promise.all([start(p1), start(`life-twin-${i}`)]);
  const [l, m] = await Promise.all([a, b].map((c) => c.callTool('browser_launch', { headless: true })));
  assert(l.status === 'ok' && m.status === 'ok' && l.port !== m.port && l.profile_dir !== m.profile_dir, 'chacun a SON Chrome (échec avant)', { l, m });
  await Promise.all([a, b].map((c) => c.callTool('browser_sessions', { action: 'close_all' })));
  a.close(); b.close();
}

if (LINUX) {
  // 127.0.0.1 pris entre-temps : Chrome écoute sur [::1] avec le MÊME numéro. S'y fier rattacherait le
  // prochain agent au Chrome d'un autre projet. Simulé, pour ne pas dépendre de l'IPv6 de la machine.
  console.log('\n=== repli de Chrome sur IPv6 ===');
  const probe = await start('life-v6-probe'), r = await probe.callTool('browser_launch', { headless: true });
  const real = readlinkSync(`/proc/${readFileSync(path.join(r.profile_dir, 'chrome.pid'), 'utf8').trim()}/exe`);
  await probe.callTool('browser_sessions', { action: 'close_all' });
  probe.close();
  const fake = path.join(home, 'chrome-v6.sh');
  writeFileSync(fake, `#!/bin/bash
for a in "$@"; do case "$a" in --remote-debugging-port=0) auto=1;; --remote-debugging-port=*) port=\${a#*=};; esac; done
[ -n "$auto" ] && exec '${real}' $([ "$(id -u)" = 0 ] && echo --no-sandbox) "$@"
echo "DevTools listening on ws://[::1]:$port/devtools/browser/x" >&2
while :; do sleep 0.2; done
`, { mode: 0o755 });
  const c = await start('life-v6', { SPECTRA_CHROME_PATH: fake }), l = await c.callTool('browser_launch', { headless: true });
  assert(l.status === 'ok' && l.port !== derived('life-v6') && await answers(l.port), 'Chrome relancé sur un port à lui, en 127.0.0.1', l);
  await c.callTool('browser_sessions', { action: 'close_all' });
  c.close();
}

console.log('\n=== départ du client ===');
for (const [how, stop] of [['stdin fermé', (c) => c.proc.stdin.end()], ...(WIN ? [] : [['SIGTERM (docker stop)', (c) => c.proc.kill('SIGTERM')], ['SIGINT', (c) => c.proc.kill('SIGINT')]])]) {
  const c = await start('life-stop'), l = await c.callTool('browser_launch', { headless: true });
  const gone = new Promise((r) => c.proc.on('exit', () => r(true)));
  stop(c);
  assert(l.status === 'ok' && (await Promise.race([gone, sleep(6000)])) && !(await answers(l.port)), `${how} : serveur et Chrome arrêtés`);
}

console.log('\n=== arrêt brutal du serveur ===');
{
  const a = await start('life-crash'), l = await a.callTool('browser_launch', { headless: true });
  a.proc.kill('SIGKILL');
  await sleep(300);
  assert(await answers(l.port), 'Chrome survit au serveur tué (prévu)');
  const b = await start('life-other');
  assert(await until(async () => !(await answers(l.port)), 8000), 'le serveur suivant ferme ce Chrome orphelin');
  b.close();
}

if (!WIN) {
  console.log('\n=== PID recyclé (volume d\'un conteneur recréé) ===');
  const project = 'life-recycled';
  const base = process.platform === 'darwin' ? path.join(home, 'Library', 'Application Support') : home;
  const profile = path.join(base, 'Spectra', 'profiles', sha(project).toString('hex').slice(0, 12));
  const innocent = spawn('sleep', ['60']);
  mkdirSync(path.join(profile, '.sessions'), { recursive: true });
  writeFileSync(path.join(profile, 'chrome.pid'), String(innocent.pid));
  writeFileSync(path.join(profile, '.lock'), String(innocent.pid));
  const macHome = process.platform === 'darwin' ? { HOME: home } : {};
  const c = await start(project, macHome);
  const l = await c.callTool('browser_launch', { headless: true });
  // sous macOS le verrou ne peut pas être démenti (pas de /proc) : seul l'innocent compte
  if (LINUX) assert(l.status === 'ok', 'un verrou périmé ne bloque pas le lancement', l);
  await c.callTool('browser_sessions', { action: 'close_all' });
  assert(innocent.exitCode === null && innocent.signalCode === null, 'le programme qui a repris le PID est intact');
  assert(!LINUX || !existsSync(path.join(profile, 'chrome.pid')), 'registre nettoyé');
  innocent.kill(); c.close();
}

console.log('\n=== doctor ===');
{
  const r = await promisify(execFile)(EXE, ['doctor'], { env: { ...process.env, ...env, SPECTRA_HEADLESS: '1' } }).catch((e) => e);
  const d = JSON.parse(r.stdout);
  assert(d.schema === 'spectra.doctor/1' && d.ok === true && d.chrome.product.includes('Chrome/'), `doctor : ${d.chrome?.product} prêt en ${d.chrome?.ready_ms} ms`, d);
}
await sleep(300);
rmSync(home, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }); // dossier créé par ce test
console.log(`\n${failureCount() === 0 ? 'OK' : 'ÉCHECS : ' + failureCount()}`);
process.exit(failureCount() === 0 ? 0 : 1);
