// Régulateur de fluidité : images/s d'une boucle requestAnimationFrame
//  - agent actif (juste après un appel d'outil)        → doit rester à plein régime
//  - repos, fenêtre sans focus (agent inactif > 2,5 s)  → doit tomber vers SPECTRA_BG_FPS (5)
// Usage : node tests/fps.mjs <spectra-server.exe>   (lance deux fois : régulateur actif, puis coupé)
import { spawn } from 'node:child_process';

const EXE = process.argv[2];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function val(t) {
  let v = t;
  for (let i = 0; i < 4; i++) {
    try { v = JSON.parse(v); } catch { break; }
    if (v && typeof v === 'object' && 'result' in v) v = v.result;
    if (typeof v !== 'string') break;
  }
  return v;
}
const parseEval = (t) => { const o = JSON.parse(t); return typeof o === 'string' ? JSON.parse(o) : o; };

function client(env) {
  const proc = spawn(EXE, [], { stdio: ['pipe', 'pipe', 'ignore'], env: { ...process.env, SPECTRA_PREWARM: '0', SPECTRA_FOCUS: '0', ...env } });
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
  const rpc = (method, params) => new Promise((res) => { const i = id++; waiting.set(i, res); proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: i, method, params }) + '\n'); });
  return {
    async init() {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'fps', version: '1' } });
      proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
    },
    async call(name, args = {}) {
      const r = await rpc('tools/call', { name, arguments: { project: 'spectra-fps', ...args } });
      return (r.result?.content || []).map((p) => p.text || '').join('\n');
    },
    close() { proc.kill(); },
  };
}

async function measure(label, env) {
  const c = client(env);
  await c.init();
  await c.call('browser_navigate', { url: 'data:text/html,<title>fps</title><canvas id=c width=300 height=100></canvas>' });
  await c.call('browser_evaluate', { expression: "window.__f=[];(function l(){__f.push(performance.now());requestAnimationFrame(l)})();'ok'" });
  // 1) agent actif : on lit 1,2 s plus tard (toujours dans la fenêtre d'activité de 2,5 s)
  await sleep(1200);
  let r = parseEval(await c.call('browser_evaluate', { expression: 'JSON.stringify({now:performance.now(),f:window.__f.slice(-400)})' }));
  const act = r.f.filter((t) => t >= r.now - 1100 && t <= r.now - 50).length;
  // 2) repos : 7 s sans aucun appel, puis on lit les 3 dernières secondes avant l'appel
  await sleep(7000);
  r = parseEval(await c.call('browser_evaluate', { expression: 'JSON.stringify({now:performance.now(),f:window.__f.slice(-800)})' }));
  const idle = r.f.filter((t) => t >= r.now - 4000 && t <= r.now - 1000).length / 3;
  console.log(`${label}: agent actif ≈ ${(act / 1.05).toFixed(0)} i/s · repos sans focus ≈ ${idle.toFixed(1)} i/s`);
  try { await c.call('browser_sessions', { action: 'close_all' }); } catch {}
  c.close();
  return { actif: act / 1.05, repos: idle };
}

const withGov = await measure('régulateur actif (5 i/s)', {});
const noGov = await measure('régulateur coupé (BG_FPS=0)', { SPECTRA_BG_FPS: '0' });
console.log(JSON.stringify({ regulateur: withGov, sans: noGov }));
process.exit(0);
