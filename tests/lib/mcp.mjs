// Client MCP minimal (stdio JSON-RPC) partagé par les tests de Spectra.
// Chaque client lance son PROPRE serveur spectra-server (comme un agent réel : un process par agent).
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { existsSync } from 'node:fs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
export const REPO_ROOT = path.resolve(__dirname, '..', '..');
export const EXE =
  process.env.SPECTRA_EXE ||
  path.join(REPO_ROOT, 'target', 'release', process.platform === 'win32' ? 'spectra-server.exe' : 'spectra-server');

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let failures = 0;
export function assert(cond, label, detail) {
  console.log(`${cond ? 'PASS' : 'FAIL'} — ${label}${!cond && detail !== undefined ? ` :: ${typeof detail === 'string' ? detail : JSON.stringify(detail)}` : ''}`);
  if (!cond) failures++;
  return cond;
}
export const failureCount = () => failures;

export function checkExe() {
  if (!existsSync(EXE)) {
    console.error(`Binaire absent : ${EXE} (construis-le avec cargo build --release -p spectra-server)`);
    process.exit(2);
  }
}

/** Lance un serveur MCP ; `env` complète l'environnement (ex. SPECTRA_ALLOW_HOSTS), `command` remplace le binaire (ex. docker run). */
export function startClient({ env = {}, project = 'spectra-test', command = [EXE] } = {}) {
  const proc = spawn(command[0], command.slice(1), { stdio: ['pipe', 'pipe', 'pipe'], env: { ...process.env, ...env } });
  let buf = '';
  const pending = new Map();
  proc.stdout.on('data', (d) => {
    buf += d.toString();
    let idx;
    while ((idx = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, idx);
      buf = buf.slice(idx + 1);
      if (!line.trim()) continue;
      let msg;
      try { msg = JSON.parse(line); } catch { continue; }
      if (msg.id !== undefined && pending.has(msg.id)) {
        pending.get(msg.id)(msg);
        pending.delete(msg.id);
      }
    }
  });
  proc.stderr.on('data', (d) => { if (process.env.SPECTRA_TEST_VERBOSE) process.stderr.write(`[server] ${d}`); });
  let nextId = 1;
  function send(method, params) {
    const id = nextId++;
    return new Promise((resolve) => {
      pending.set(id, resolve);
      proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });
  }
  /** Rend le texte brut (ou l'objet JSON si le texte en est un) ; `.__raw` = réponse complète. */
  async function callTool(name, args = {}, { withProject = true } = {}) {
    const res = await send('tools/call', { name, arguments: withProject ? { project, ...args } : args });
    if (res.error) return { __error: res.error };
    const text = res.result?.content?.find((c) => c.type === 'text')?.text;
    let out;
    try { out = JSON.parse(text); } catch { out = text; }
    if (out && typeof out === 'object') Object.defineProperty(out, '__raw', { value: res.result, enumerable: false });
    return out;
  }
  async function listTools() {
    const res = await send('tools/list', {});
    return res.result?.tools ?? [];
  }
  async function init() {
    await send('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'spectra-test', version: '0.0.1' } });
    proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
    await sleep(150);
  }
  function close() { try { proc.stdin.end(); proc.kill(); } catch {} }
  return { proc, init, callTool, listTools, close, send };
}

/** Petit serveur HTTP local ; `routes(req, res)` rend true si la requête est traitée. */
export function serve(handler, host = '127.0.0.1') {
  return new Promise((resolve) => {
    const server = createServer(handler);
    server.listen(0, host, () => resolve({ server, port: server.address().port, url: `http://${host}:${server.address().port}` }));
  });
}
