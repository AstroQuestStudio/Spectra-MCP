/* Sonde de mesure de la revue de design (Spectra). Injectée par design.rs via include_str!.
 *
 * - Une seule exécution par condition (largeur x thème). SYNCHRONE : elle rend une chaîne JSON.
 * - Ne modifie PAS la page (aucune écriture DOM, aucun style posé, pas de défilement).
 * - Le profil de style est de la DONNÉE : `CONFIG` ne contient que des chaînes (motifs, sélecteurs,
 *   noms de propriétés). Rien n'est évalué comme du code ; les regex sont compilées avec
 *   `new RegExp(...)` sous try/catch, appliquées à des textes bornés (300 car.).
 * - Limites connues : le shadow DOM (ouvert ou fermé) et les iframes ne sont PAS parcourus
 *   (ils sont comptés dans `shadow_roots` / `iframes`) ; l'opacité des ancêtres, les mix-blend-mode,
 *   les images/dégradés de fond ne sont pas intégrés au calcul du fond effectif (marqué `bg_uncertain`).
 *
 * Le marqueur de configuration passé en argument à la dernière ligne est remplacé côté Rust par l'objet
 * JSON de configuration (une seule occurrence de ce marqueur dans le fichier).
 */
(function (CONFIG) {
  'use strict';
  var MAXEL = Math.max(20, Math.min(CONFIG.maxElements || 400, 1000));
  var MAXWALK = 25000;
  var SKIP = { SCRIPT: 1, STYLE: 1, NOSCRIPT: 1, TEMPLATE: 1, HEAD: 1, META: 1, LINK: 1, TITLE: 1, BR: 1, WBR: 1, BASE: 1 };
  var INTERACTIVE_ROLES = { button: 1, link: 1, checkbox: 1, menuitem: 1, menuitemcheckbox: 1, menuitemradio: 1, tab: 1, switch: 1, radio: 1, option: 1, combobox: 1, slider: 1, textbox: 1, searchbox: 1, spinbutton: 1, treeitem: 1 };
  var GENERIC_FAMILIES = { 'sans-serif': 1, serif: 1, monospace: 1, cursive: 1, fantasy: 1, 'system-ui': 1, 'ui-sans-serif': 1, 'ui-serif': 1, 'ui-monospace': 1, 'ui-rounded': 1 };

  var doc = document, root = doc.documentElement, body = doc.body;
  var vw = window.innerWidth, vh = window.innerHeight;
  var sx = window.scrollX || 0, sy = window.scrollY || 0;
  var out = {
    url: String(location.href).slice(0, 300),
    inner_w: vw, inner_h: vh,
    scheme: (window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches) ? 'dark' : 'light',
    page: {
      scroll_w: Math.max(root.scrollWidth, body ? body.scrollWidth : 0), client_w: root.clientWidth,
      scroll_h: Math.max(root.scrollHeight, body ? body.scrollHeight : 0), client_h: root.clientHeight
    },
    elements: [], total_elements: 0, truncated: false, shadow_roots: 0, iframes: 0,
    families: {}, font_sizes: {}, bands: [],
    css_hits: [], selector_hits: [], text_hits: [],
    important: { inline: 0, sheets: 0, scanned_rules: 0, samples: [] },
    notes: []
  };
  if (!body) { out.notes.push('document.body absent'); return JSON.stringify(out); }

  /* ---------- utilitaires ---------- */
  var r1 = function (n) { return Math.round(n * 10) / 10; };
  var csCache = new WeakMap();
  function cs(el) {
    var c = csCache.get(el);
    if (!c) { c = getComputedStyle(el); csCache.set(el, c); }
    return c;
  }
  var colorCache = {};
  var ctx = null;
  function canvasCtx() {
    if (!ctx) { var cv = doc.createElement('canvas'); cv.width = cv.height = 1; ctx = cv.getContext('2d', { willReadFrequently: true }); }
    return ctx;
  }
  /* "rgb(r, g, b)" / "rgba(r, g, b, a)" / "rgb(r g b / a)" ; sinon (oklch, color(), lab…) repli par canvas. */
  function parseColor(s) {
    if (!s || s === 'transparent') return [0, 0, 0, 0];
    var hit = colorCache[s];
    if (hit) return hit;
    var res = null;
    var m = /^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:\s*[,/]\s*([\d.]+%?))?\s*\)$/.exec(s);
    if (m) {
      var a = 1;
      if (m[4] !== undefined) a = m[4].slice(-1) === '%' ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
      res = [Math.round(+m[1]), Math.round(+m[2]), Math.round(+m[3]), Math.max(0, Math.min(1, a))];
    } else {
      try {
        var c = canvasCtx();
        c.clearRect(0, 0, 1, 1);
        c.fillStyle = '#000';
        c.fillStyle = s;
        c.fillRect(0, 0, 1, 1);
        var d = c.getImageData(0, 0, 1, 1).data;
        res = [d[0], d[1], d[2], d[3] / 255];
      } catch (e) { res = null; }
    }
    colorCache[s] = res;
    return res;
  }
  var px = function (v) { var n = parseFloat(v); return isFinite(n) ? n : 0; };

  /* Fond effectif : composition des fonds d'ancêtres (alpha géré) sur blanc (canevas par défaut). */
  var bgCache = new WeakMap();
  function effBg(el) {
    if (!el || el.nodeType !== 1) return { rgb: [255, 255, 255], unc: false };
    var hit = bgCache.get(el);
    if (hit) return hit;
    var c = cs(el);
    var own = parseColor(c.backgroundColor);
    var unc = false;
    if (c.backgroundImage && c.backgroundImage !== 'none') unc = true;
    if (c.backdropFilter && c.backdropFilter !== 'none') unc = true;
    var res;
    if (own && own[3] >= 0.999 && !unc) res = { rgb: [own[0], own[1], own[2]], unc: false };
    else {
      var up = el === root ? { rgb: [255, 255, 255], unc: false } : effBg(el.parentElement || root);
      if (!own || own[3] === 0) res = { rgb: up.rgb, unc: up.unc || unc };
      else {
        var a = own[3];
        res = { rgb: [Math.round(own[0] * a + up.rgb[0] * (1 - a)), Math.round(own[1] * a + up.rgb[1] * (1 - a)), Math.round(own[2] * a + up.rgb[2] * (1 - a))], unc: up.unc || unc };
      }
    }
    bgCache.set(el, res);
    return res;
  }

  /* Ancêtre qui rogne (overflow-x != visible) : un enfant qui dépasse n'élargit pas la page. */
  var clipCache = new WeakMap();
  function clippedByAncestor(el) {
    var p = el.parentElement;
    if (!p || p === body || p === root) return false;
    var hit = clipCache.get(el);
    if (hit !== undefined) return hit;
    var ox = cs(p).overflowX;
    var res = (ox !== 'visible') || clippedByAncestor(p);
    clipCache.set(el, res);
    return res;
  }

  /* Sélecteur CSS court et stable : tag#id | tag[data-testid] | tag.classes ; remonte jusqu'à l'unicité (4 niveaux max). */
  function looksGenerated(s) { return s.length > 24 || /\d{3,}/.test(s) || /^[a-z]{0,2}[A-Za-z0-9_-]{0,3}[0-9a-f]{6,}$/.test(s) || /^(css|sc|jsx|svelte|_)[-_]?[a-z0-9]{4,}$/i.test(s) || /^:r[0-9a-z]+:$/.test(s); }
  function esc(s) { return (window.CSS && CSS.escape) ? CSS.escape(s) : String(s).replace(/[^\w-]/g, '\\$&'); }
  function part(el) {
    var tag = el.tagName.toLowerCase();
    if (el.id && !looksGenerated(el.id)) return tag + '#' + esc(el.id);
    var tid = el.getAttribute('data-testid') || el.getAttribute('data-test') || el.getAttribute('data-cy');
    if (tid && tid.length < 40) return tag + '[data-testid="' + tid.replace(/"/g, '') + '"]';
    var cls = [];
    var cl = el.classList;
    for (var i = 0; i < cl.length && cls.length < 2; i++) if (!looksGenerated(cl[i]) && !/[:\[\]\/!]/.test(cl[i])) cls.push('.' + esc(cl[i]));
    if (cls.length) return tag + cls.join('');
    var role = el.getAttribute('role');
    if (role) return tag + '[role="' + role + '"]';
    var al = el.getAttribute('aria-label');
    if (al && al.length < 30) return tag + '[aria-label="' + al.replace(/"/g, '') + '"]';
    return tag;
  }
  function nth(el) {
    var p = el.parentElement;
    if (!p) return '';
    var n = 0, tag = el.tagName;
    for (var c = p.firstElementChild; c; c = c.nextElementSibling) if (c.tagName === tag) { n++; if (c === el) break; }
    return ':nth-of-type(' + n + ')';
  }
  function uniq(sel) { try { return doc.querySelectorAll(sel).length === 1; } catch (e) { return false; } }
  function shortSel(el) {
    var parts = [], cur = el, sel = '';
    for (var depth = 0; cur && cur !== root && depth < 4; depth++) {
      parts.unshift(part(cur));
      sel = parts.join(' > ');
      if (uniq(sel)) return sel.slice(0, 160);
      cur = cur.parentElement;
    }
    var withNth = part(el) + nth(el);
    sel = (el.parentElement && el.parentElement !== body ? part(el.parentElement) + ' > ' : '') + withNth;
    return sel.slice(0, 160);
  }

  function ownText(el) {
    var t = '';
    for (var n = el.firstChild; n; n = n.nextSibling) if (n.nodeType === 3) t += n.nodeValue;
    return t.replace(/\s+/g, ' ').trim();
  }
  function label(el, own) {
    var t = own || el.getAttribute('aria-label') || el.getAttribute('title') || el.getAttribute('alt') || el.getAttribute('placeholder') || '';
    if (!t && (el.tagName === 'A' || el.tagName === 'BUTTON' || el.getAttribute('role'))) t = (el.textContent || '').replace(/\s+/g, ' ').trim();
    return t.slice(0, 60);
  }
  function isInteractive(el, c) {
    var tag = el.tagName;
    if (tag === 'A') return el.hasAttribute('href');
    if (tag === 'BUTTON' || tag === 'SELECT' || tag === 'TEXTAREA' || tag === 'SUMMARY') return true;
    if (tag === 'INPUT') return (el.type || '').toLowerCase() !== 'hidden';
    var role = (el.getAttribute('role') || '').toLowerCase();
    if (role && INTERACTIVE_ROLES[role]) return true;
    var ti = el.getAttribute('tabindex');
    if (ti !== null && parseInt(ti, 10) >= 0) return true;
    if (el.getAttribute('contenteditable') === 'true') return true;
    if (el.hasAttribute('onclick')) return true;
    return false;
  }

  var fontCache = {};
  function avgChar(c) {
    var font = c.fontStyle + ' ' + c.fontWeight + ' ' + c.fontSize + ' ' + c.fontFamily;
    if (fontCache[font]) return fontCache[font];
    var v = 0;
    try {
      var cx = canvasCtx();
      cx.font = font;
      var sample = 'abcdefghijklmnopqrstuvwxyz etaoin shrdlu 0123456789';
      v = cx.measureText(sample).width / sample.length;
    } catch (e) { v = 0; }
    if (!v || !isFinite(v)) v = px(c.fontSize) * 0.5;
    fontCache[font] = v;
    return v;
  }

  function parseShadows(str) {
    if (!str || str === 'none') return [];
    var layers = [], depth = 0, cur = '';
    for (var i = 0; i < str.length; i++) {
      var ch = str[i];
      if (ch === '(') depth++;
      else if (ch === ')') depth--;
      if (ch === ',' && depth === 0) { layers.push(cur); cur = ''; } else cur += ch;
    }
    if (cur) layers.push(cur);
    var res = [];
    for (var k = 0; k < layers.length && k < 8; k++) {
      var s = layers[k].trim();
      var inset = /\binset\b/.test(s);
      s = s.replace(/\binset\b/, '');
      var col = /(rgba?\([^)]*\)|#[0-9a-fA-F]{3,8}|color\([^)]*\)|[a-z]+\([^)]*\))/.exec(s);
      var alpha = 1;
      if (col) {
        var pc = parseColor(col[1]);
        if (pc) alpha = pc[3];
        s = s.replace(col[1], '');
      }
      var nums = s.trim().split(/\s+/).map(parseFloat).filter(function (n) { return isFinite(n); });
      res.push({ x: nums[0] || 0, y: nums[1] || 0, blur: nums[2] || 0, spread: nums[3] || 0, inset: inset, alpha: Math.round(alpha * 100) / 100 });
    }
    return res;
  }

  /* Configuration du profil, compilée une fois (try/catch : un motif invalide est ignoré et signalé). */
  var cssRules = [], selRules = [], textRules = [];
  (CONFIG.forbidCss || []).forEach(function (r, idx) {
    var re = null;
    if (r.pattern) { try { re = new RegExp(r.pattern, r.flags || 'i'); } catch (e) { out.notes.push('motif invalide (' + r.rule + '): ' + String(e.message).slice(0, 80)); return; } }
    cssRules.push({ rule: r.rule, idx: r.idx !== undefined ? r.idx : idx, property: String(r.property || ''), re: re, hits: 0 });
  });
  (CONFIG.forbidSelectors || []).forEach(function (r, idx) { selRules.push({ rule: r.rule, idx: r.idx !== undefined ? r.idx : idx, selector: String(r.selector || '') }); });
  (CONFIG.forbidText || []).forEach(function (r, idx) {
    var re = null;
    try { re = new RegExp(r.pattern, r.flags || 'i'); } catch (e) { out.notes.push('motif texte invalide (' + r.rule + '): ' + String(e.message).slice(0, 80)); return; }
    textRules.push({ rule: r.rule, idx: r.idx !== undefined ? r.idx : idx, re: re, hits: 0 });
  });

  function pageRect(el) {
    var r = el.getBoundingClientRect();
    return { x: r1(r.left + sx), y: r1(r.top + sy), w: r1(r.width), h: r1(r.height) };
  }

  /* ---------- parcours ---------- */
  var cands = []; // {score, order, data}
  var bands = {};
  function band(y) {
    var i = Math.max(0, Math.floor(y / Math.max(vh, 1)));
    if (i > 11) i = 11;
    return bands[i] || (bands[i] = { screen: i, interactive: 0, text_blocks: 0 });
  }
  var walked = 0, order = 0;
  var walker = doc.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, {
    acceptNode: function (n) {
      if (SKIP[n.tagName]) return NodeFilter.FILTER_REJECT;
      if (n.namespaceURI === 'http://www.w3.org/2000/svg' && n.tagName.toLowerCase() !== 'svg') return NodeFilter.FILTER_REJECT;
      return NodeFilter.FILTER_ACCEPT;
    }
  });
  var node = body;
  var first = true;
  while (true) {
    if (first) { first = false; } else { node = walker.nextNode(); if (!node) break; }
    if (++walked > MAXWALK) { out.truncated = true; out.notes.push('parcours interrompu après ' + MAXWALK + ' nœuds'); break; }
    var el = node;
    if (el.shadowRoot) out.shadow_roots++;
    if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') out.iframes++;
    var rect = el.getBoundingClientRect();
    if (rect.width < 1 || rect.height < 1) continue; // invisible ou « visually-hidden »
    var c = cs(el);
    if (c.display === 'none' || c.visibility === 'hidden' || c.visibility === 'collapse') continue;
    var opacity = parseFloat(c.opacity);
    if (opacity === 0) continue;
    out.total_elements++;

    var text = el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' ? '' : ownText(el);
    var hasText = text.length > 0;
    var inter = isInteractive(el, c);
    var pageY = rect.top + sy;

    /* règles « interdit » : calculées sur TOUS les éléments visibles (pas seulement les 400 retenus) */
    for (var i1 = 0; i1 < cssRules.length; i1++) {
      var cr = cssRules[i1];
      if (cr.hits >= 60) continue;
      var val = c.getPropertyValue(cr.property);
      if (!val) continue;
      if (cr.re ? cr.re.test(val.slice(0, 300)) : (val !== 'none' && val !== 'normal' && val !== 'auto' && val !== '0px')) {
        cr.hits++;
        out.css_hits.push({ rule: cr.rule, idx: cr.idx, property: cr.property, value: val.slice(0, 120), sel: shortSel(el), tag: el.tagName.toLowerCase(), text: label(el, text), rect: pageRect(el) });
      }
    }
    if (hasText) {
      var t300 = text.slice(0, 300);
      for (var i2 = 0; i2 < textRules.length; i2++) {
        var tr = textRules[i2];
        if (tr.hits >= 40) continue;
        var mm = tr.re.exec(t300);
        if (mm) {
          tr.hits++;
          out.text_hits.push({ rule: tr.rule, idx: tr.idx, matched: String(mm[0]).slice(0, 60), sel: shortSel(el), tag: el.tagName.toLowerCase(), text: label(el, text), rect: pageRect(el) });
        }
      }
    }

    var fam = '';
    var fs = px(c.fontSize);
    if (hasText) {
      fam = (c.fontFamily.split(',')[0] || '').trim().replace(/^["']|["']$/g, '').toLowerCase();
      out.families[fam] = (out.families[fam] || 0) + 1;
      var fk = String(r1(fs));
      out.font_sizes[fk] = (out.font_sizes[fk] || 0) + 1;
    }
    var blockText = hasText && c.display !== 'inline';
    if (inter && !el.disabled) band(pageY).interactive++;
    if (blockText) band(pageY).text_blocks++;

    /* éléments pertinents (bornés) */
    var sh = (c.boxShadow && c.boxShadow !== 'none') ? parseShadows(c.boxShadow) : [];
    var corners = [c.borderTopLeftRadius, c.borderTopRightRadius, c.borderBottomRightRadius, c.borderBottomLeftRadius];
    var rad = 0;
    for (var ci = 0; ci < 4; ci++) {
      var cv = corners[ci] || '0px', rv = px(cv);
      if (cv.indexOf('%') >= 0) rv = Math.min(rect.width, rect.height) * rv / 100;
      if (rv > rad) rad = rv;
    }
    var half = Math.min(rect.width, rect.height) / 2;
    var pill = rad > 0 && rad >= half - 0.5;
    if (rad > half) rad = half;
    var ownBg = parseColor(c.backgroundColor);
    var hasBox = sh.length > 0 || rad > 0 || (ownBg && ownBg[3] > 0.05) || (c.textShadow && c.textShadow !== 'none');
    var sw = el.scrollWidth, cw = el.clientWidth;
    var disp = c.display;
    var spill = disp !== 'inline' && cw > 0 && sw > cw + 1;
    var off = rect.right > vw + 1 && c.position !== 'fixed' && !clippedByAncestor(el);
    if (el === body) continue; // le débordement de la page est mesuré par `page`, pas par <body>
    var score = (off || spill) ? 4 : inter ? 3 : hasText ? 2 : hasBox ? 1 : 0;
    if (score === 0) continue;

    var color = parseColor(c.color);
    var bg = effBg(el);
    var bdc = null;
    if (px(c.borderTopWidth) > 0 && c.borderTopStyle !== 'none') bdc = parseColor(c.borderTopColor);
    var contentW = Math.max(0, cw - px(c.paddingLeft) - px(c.paddingRight));
    var cpl = null;
    if (hasText && disp !== 'inline' && text.length >= 60 && contentW > 0) {
      cpl = Math.min(Math.floor(contentW / avgChar(c)), text.length);
    }
    cands.push({
      score: score, order: order++,
      data: {
        sel: null, tag: el.tagName.toLowerCase(), text: label(el, text),
        rect: { x: r1(rect.left + sx), y: r1(pageY), w: r1(rect.width), h: r1(rect.height) },
        interactive: inter, disabled: !!el.disabled || el.getAttribute('aria-disabled') === 'true',
        inline: disp === 'inline', has_text: hasText, fixed: c.position === 'fixed', off: off,
        color: color, bg: bg.rgb, bg_uncertain: bg.unc, bg_own: ownBg, border_color: bdc,
        opacity: opacity,
        font_size: r1(fs), font_weight: parseInt(c.fontWeight, 10) || 400, font_family: fam, cpl: cpl,
        sw: sw, cw: cw, overflow_x: c.overflowX, text_overflow: c.textOverflow,
        pad: [px(c.paddingTop), px(c.paddingRight), px(c.paddingBottom), px(c.paddingLeft)].map(r1),
        mar: [px(c.marginTop), px(c.marginRight), px(c.marginBottom), px(c.marginLeft)].map(r1),
        gap: [px(c.rowGap), px(c.columnGap)].map(r1),
        radius: r1(rad), pill: pill, shadows: sh,
        text_shadow: !!(c.textShadow && c.textShadow !== 'none')
      },
      el: el
    });
  }

  /* bornage : par score décroissant puis ordre DOM, restitué dans l'ordre DOM */
  if (cands.length > MAXEL) {
    out.truncated = true;
    cands.sort(function (a, b) { return b.score - a.score || a.order - b.order; });
    cands = cands.slice(0, MAXEL);
    cands.sort(function (a, b) { return a.order - b.order; });
    out.notes.push('éléments retenus : ' + MAXEL + ' sur ' + out.total_elements + ' visibles');
  }
  for (var k = 0; k < cands.length; k++) {
    var d = cands[k].data;
    d.sel = shortSel(cands[k].el);
    out.elements.push(d);
  }

  /* sélecteurs interdits */
  selRules.forEach(function (sr) {
    if (!sr.selector) return;
    try {
      var list = doc.querySelectorAll(sr.selector);
      var shown = 0;
      for (var q = 0; q < list.length && shown < 20; q++) {
        var e2 = list[q];
        var r2 = e2.getBoundingClientRect();
        if (r2.width < 1 && r2.height < 1) continue;
        shown++;
        out.selector_hits.push({ rule: sr.rule, idx: sr.idx, count: list.length, sel: shortSel(e2), tag: e2.tagName.toLowerCase(), text: label(e2, ownText(e2)), rect: pageRect(e2) });
      }
    } catch (e) { out.notes.push('sélecteur invalide (' + sr.rule + '): ' + sr.selector.slice(0, 60)); }
  });

  /* !important : styles en ligne + feuilles lisibles (les feuilles inter-origines sont ignorées) */
  if (CONFIG.important) {
    try {
      var all = body.querySelectorAll('[style]');
      for (var s = 0; s < all.length; s++) {
        var st = all[s].getAttribute('style') || '';
        if (st.indexOf('!important') >= 0) { out.important.inline++; if (out.important.samples.length < 5) out.important.samples.push(shortSel(all[s])); }
      }
    } catch (e) { /* ignoré */ }
    var scanned = 0;
    for (var si = 0; si < doc.styleSheets.length && scanned < 8000; si++) {
      var rules;
      try { rules = doc.styleSheets[si].cssRules; } catch (e) { out.notes.push('feuille inter-origine non lisible (!important non compté)'); continue; }
      if (!rules) continue;
      for (var ri = 0; ri < rules.length && scanned < 8000; ri++, scanned++) {
        var ru = rules[ri];
        if (!ru.style) continue;
        for (var pi = 0; pi < ru.style.length; pi++) {
          if (ru.style.getPropertyPriority(ru.style[pi]) === 'important') { out.important.sheets++; if (out.important.samples.length < 5) out.important.samples.push(String(ru.selectorText || '').slice(0, 60)); break; }
        }
      }
    }
    out.important.scanned_rules = scanned;
  }

  Object.keys(bands).sort(function (a, b) { return a - b; }).forEach(function (key) { out.bands.push(bands[key]); });
  if (out.shadow_roots) out.notes.push(out.shadow_roots + ' shadow root(s) non parcourus');
  if (out.iframes) out.notes.push(out.iframes + ' iframe(s) non parcourues');
  return JSON.stringify(out);
})(__SPECTRA_CONFIG__)
