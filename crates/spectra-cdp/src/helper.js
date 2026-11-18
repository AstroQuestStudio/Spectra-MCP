// Script injecté dans chaque page par Spectra (avant tout script de la page).
// 1) Régulateur de fluidité : au premier plan, aucun changement (fluide comme un
//    navigateur normal). En arrière-plan (fenêtre sans focus) ET quand l'agent
//    n'agit pas, les boucles requestAnimationFrame sont plafonnées à __BG_FPS__ i/s
//    pour ne pas consommer le CPU/GPU pour rien.
// 2) Mémoire des interactions de l'utilisateur (dernier clic, champ actif), pour
//    le mode copilote : browser_context sait où l'utilisateur en est.
(() => {
  if (window.__sp) return;
  const sp = (window.__sp = { active: false, last: {}, t: 0 });
  const fps = __BG_FPS__;
  if (fps > 0) {
    const raf = window.requestAnimationFrame.bind(window);
    const gap = 1000 / fps;
    const live = new Set();
    let nid = 1;
    let lastT = -1e9;
    window.requestAnimationFrame = (cb) => {
      const id = nid++;
      live.add(id);
      const tick = () =>
        raf((t) => {
          if (!live.has(id)) return;
          // même image que le dernier rappel : on laisse passer (lots de rappels)
          if (sp.active || document.hasFocus() || t === lastT || t - lastT >= gap - 8) {
            live.delete(id);
            lastT = t;
            cb(t);
          } else {
            setTimeout(tick, Math.max(8, gap - (t - lastT)));
          }
        });
      tick();
      return id;
    };
    window.cancelAnimationFrame = (id) => {
      live.delete(id);
    };
  }
  const rec = (k) => (e) => {
    sp.last[k] = e.target;
    sp.t = Date.now();
  };
  // Enregistrement de recette : Spectra pose sp.rec = true ; seuls les gestes de l'UTILISATEUR
  // (pas ceux de l'agent, qui passent par sp.active) sont retenus.
  sp.rec = false;
  sp.evq = [];
  const push = (type) => (e) => {
    if (!sp.rec || sp.active || sp.evq.length > 2000) return;
    const el = e.target;
    sp.evq.push({ type, el, value: el && 'value' in el ? String(el.value) : '', key: e.key || '' });
  };
  addEventListener('click', push('click'), true);
  addEventListener('input', push('input'), true);
  addEventListener('change', push('change'), true);
  addEventListener('keydown', (e) => { if (['Enter', 'Escape', 'Tab'].includes(e.key)) push('key')(e); }, true);
  addEventListener('click', rec('click'), true);
  addEventListener('focusin', rec('focus'), true);
  addEventListener('input', rec('input'), true);
})();
