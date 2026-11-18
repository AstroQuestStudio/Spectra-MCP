// Audit accessibilité + performance d'une page. Évalué dans la page ; renvoie une
// chaîne JSON. Les éléments fautifs sont gardés dans window.__spAudit (indexés) pour
// que Spectra leur donne des refs. Aucune dépendance externe.
(() => {
  const out = { issues: [], perf: {}, stats: {} };
  const els = (window.__spAudit = []);
  const add = (rule, sev, msg, el, extra) => {
    els.push(el || null);
    out.issues.push(Object.assign({ rule, sev, msg, i: els.length - 1 }, extra || {}));
  };
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return false;
    const cs = getComputedStyle(el);
    return cs.visibility !== 'hidden' && cs.display !== 'none' && parseFloat(cs.opacity) > 0;
  };
  const txt = (el) => (el.textContent || '').replace(/\s+/g, ' ').trim();
  const accName = (el) => {
    const v = (s) => (s || '').trim();
    if (v(el.getAttribute('aria-label'))) return 'x';
    const lb = el.getAttribute('aria-labelledby');
    if (lb && lb.split(/\s+/).some((id) => v((document.getElementById(id) || {}).textContent))) return 'x';
    if (el.labels && el.labels.length && [...el.labels].some((l) => v(l.textContent))) return 'x';
    if (v(el.getAttribute('title'))) return 'x';
    if (el.tagName === 'INPUT' && ['button', 'submit', 'reset'].includes(el.type) && v(el.value)) return 'x';
    if (el.tagName === 'INPUT' && el.type === 'image' && v(el.alt)) return 'x';
    if (v(el.getAttribute('placeholder'))) return 'x';
    if (v(txt(el))) return 'x';
    if (el.querySelector('img[alt]:not([alt=""]), svg title, [aria-label]')) return 'x';
    return '';
  };

  // ── Page ──
  const html = document.documentElement;
  if (!html.getAttribute('lang')) add('lang', 'critical', "attribut lang manquant sur <html>", html);
  if (!document.title || !document.title.trim()) add('title', 'serious', 'titre de page manquant', html);
  if (!document.querySelector('meta[name=viewport]')) add('viewport', 'moderate', 'meta viewport manquante (mobile)', html);
  if (!document.querySelector('main, [role=main]')) add('main', 'moderate', "pas de repère <main>", html);

  // ── Éléments ──
  const unnamed = { button: [], link: [], field: [] };
  document.querySelectorAll('button, [role=button], a[href], [role=link], input:not([type=hidden]), select, textarea, [role=textbox], [role=combobox], [role=checkbox], [role=radio], [role=switch]').forEach((el) => {
    if (!visible(el) || el.disabled || el.getAttribute('aria-hidden') === 'true') return;
    if (accName(el)) return;
    const tag = el.tagName;
    const kind = tag === 'A' || el.getAttribute('role') === 'link' ? 'link' : tag === 'BUTTON' || el.getAttribute('role') === 'button' ? 'button' : 'field';
    unnamed[kind].push(el);
  });
  for (const [k, list] of Object.entries(unnamed)) {
    if (!list.length) continue;
    const lbl = k === 'field' ? 'champ' : k === 'link' ? 'lien' : 'bouton';
    add('name-' + k, 'critical', `${lbl}(s) sans nom accessible`, list[0], { n: list.length, more: list.slice(1, 3).map((e) => { els.push(e); return els.length - 1; }) });
  }

  const noAlt = [];
  document.querySelectorAll('img').forEach((im) => {
    if (!visible(im) || im.getAttribute('role') === 'presentation' || im.getAttribute('aria-hidden') === 'true') return;
    if (im.getAttribute('alt') === null) noAlt.push(im);
  });
  if (noAlt.length) add('img-alt', 'serious', 'image(s) sans attribut alt', noAlt[0], { n: noAlt.length, more: noAlt.slice(1, 3).map((e) => { els.push(e); return els.length - 1; }) });

  // titres
  const heads = [...document.querySelectorAll('h1,h2,h3,h4,h5,h6,[role=heading]')].filter(visible);
  let prev = 0;
  const h1s = heads.filter((h) => (h.tagName === 'H1' || h.getAttribute('aria-level') === '1')).length;
  if (heads.length && h1s === 0) add('h1', 'moderate', 'aucun titre de niveau 1', heads[0]);
  if (h1s > 1) add('h1-multi', 'moderate', `${h1s} titres de niveau 1`, heads[0], { n: h1s });
  for (const h of heads) {
    const lvl = h.tagName.length === 2 && h.tagName[0] === 'H' ? +h.tagName[1] : +(h.getAttribute('aria-level') || 0);
    if (lvl && prev && lvl - prev > 1) { add('heading-skip', 'moderate', `saut de niveau de titre h${prev} → h${lvl}`, h); break; }
    if (lvl) prev = lvl;
  }

  // ids en double
  const seen = new Map();
  document.querySelectorAll('[id]').forEach((e) => { if (e.id) seen.set(e.id, (seen.get(e.id) || []).concat(e)); });
  const dups = [...seen.entries()].filter(([, l]) => l.length > 1);
  if (dups.length) add('dup-id', 'moderate', `id en double : ${dups.slice(0, 3).map(([i]) => '#' + i).join(', ')}`, dups[0][1][1], { n: dups.length });

  // tabindex > 0
  const tabs = [...document.querySelectorAll('[tabindex]')].filter((e) => +e.getAttribute('tabindex') > 0);
  if (tabs.length) add('tabindex', 'moderate', 'tabindex positif (ordre de tabulation artificiel)', tabs[0], { n: tabs.length });

  // taille des cibles (WCAG 2.2 : 24×24 px)
  const small = [];
  document.querySelectorAll('button, [role=button], input:not([type=hidden]):not([type=checkbox]):not([type=radio]), select, a[href]').forEach((el) => {
    if (!visible(el) || el.disabled) return;
    const cs = getComputedStyle(el);
    if (el.tagName === 'A' && (cs.display === 'inline' || el.closest('p, li, td'))) return; // lien en ligne : exempté
    const r = el.getBoundingClientRect();
    if (r.width < 24 || r.height < 24) small.push(el);
  });
  if (small.length) add('target-size', 'moderate', 'cible(s) tactile(s) < 24×24 px', small[0], { n: small.length, more: small.slice(1, 3).map((e) => { els.push(e); return els.length - 1; }) });

  // contraste
  const parse = (c) => {
    const m = /^rgba?\(\s*([\d.]+)[ ,]+([\d.]+)[ ,]+([\d.]+)(?:[ ,/]+([\d.]+%?))?\s*\)$/.exec(c);
    if (!m) return null;
    let a = m[4] === undefined ? 1 : m[4].endsWith('%') ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
    return [+m[1], +m[2], +m[3], a];
  };
  const lum = ([r, g, b]) => {
    const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
    return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
  };
  const bgOf = (el) => {
    let e = el, acc = null;
    while (e && e.nodeType === 1) {
      const cs = getComputedStyle(e);
      if (cs.backgroundImage && cs.backgroundImage !== 'none') return null; // dégradé/image : inconnu
      const c = parse(cs.backgroundColor);
      if (c && c[3] > 0) {
        if (c[3] >= 0.99) return acc ? [c[0] * 1, c[1], c[2]] : [c[0], c[1], c[2]];
        acc = c; // fond translucide : approximation, on continue
      }
      e = e.parentElement;
    }
    return [255, 255, 255];
  };
  const pairs = new Map();
  let checked = 0, unknown = 0;
  const walker = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_TEXT);
  let node, guard = 0;
  while ((node = walker.nextNode()) && guard++ < 6000) {
    if (!node.nodeValue.trim()) continue;
    const el = node.parentElement;
    if (!el || !visible(el) || ['SCRIPT', 'STYLE', 'NOSCRIPT'].includes(el.tagName)) continue;
    const cs = getComputedStyle(el);
    const fg = parse(cs.color), bg = bgOf(el);
    if (!fg || !bg) { unknown++; continue; }
    checked++;
    const a = fg[3];
    const f = [fg[0] * a + bg[0] * (1 - a), fg[1] * a + bg[1] * (1 - a), fg[2] * a + bg[2] * (1 - a)];
    const l1 = lum(f), l2 = lum(bg);
    const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    const px = parseFloat(cs.fontSize), bold = parseInt(cs.fontWeight, 10) >= 700;
    const large = px >= 24 || (px >= 18.66 && bold);
    const need = large ? 3 : 4.5;
    if (ratio < need) {
      const key = f.map(Math.round).join(',') + '/' + bg.join(',') + (large ? 'L' : '');
      const p = pairs.get(key) || { ratio, need, n: 0, el, fg: f.map(Math.round), bg };
      p.n++;
      pairs.set(key, p);
    }
  }
  out.stats.contrastChecked = checked;
  out.stats.contrastUnknown = unknown;
  const hex = (c) => '#' + c.map((v) => Math.round(v).toString(16).padStart(2, '0')).join('');
  [...pairs.values()].sort((a, b) => b.n - a.n).slice(0, 4).forEach((p) =>
    add('contrast', 'serious', `contraste ${p.ratio.toFixed(1)}:1 (min ${p.need}) ${hex(p.fg)} sur ${hex(p.bg)}`, p.el, { n: p.n }));

  // ── Performance ──
  try {
    const nav = performance.getEntriesByType('navigation')[0];
    if (nav) {
      out.perf.ttfb = Math.round(nav.responseStart);
      out.perf.dcl = Math.round(nav.domContentLoadedEventEnd);
      out.perf.load = Math.round(nav.loadEventEnd);
    }
    const res = performance.getEntriesByType('resource');
    const size = (r) => r.transferSize || r.encodedBodySize || 0;
    out.perf.req = res.length;
    out.perf.kb = Math.round(res.reduce((a, r) => a + size(r), 0) / 1024);
    out.perf.top = [...res].sort((a, b) => size(b) - size(a)).slice(0, 3).map((r) => ({ u: r.name.replace(/^https?:\/\/[^/]+/, '').slice(-48), kb: Math.round(size(r) / 1024) }));
    out.perf.dom = document.getElementsByTagName('*').length;
    const v = window.__spectraVitals;
    if (v) { out.perf.lcp = Math.round(v.lcp); out.perf.cls = +v.cls.toFixed(3); }
    out.perf.heapMb = performance.memory ? Math.round(performance.memory.usedJSHeapSize / 1048576) : null;
  } catch (e) {}
  return JSON.stringify(out);
})()
