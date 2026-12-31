use crate::params_types::FieldValue;
use anyhow::{Context, Result};
use chromiumoxide::cdp::browser_protocol::dom::{
    BackendNodeId, FocusParams, GetBoxModelParams, ResolveNodeParams,
    ScrollIntoViewIfNeededParams, SetFileInputFilesParams,
};
use chromiumoxide::cdp::browser_protocol::input::{
    DispatchDragEventParams, DispatchDragEventType, EventDragIntercepted, SetInterceptDragsParams,
    DispatchKeyEventParams, DispatchKeyEventType, DispatchMouseEventParams, DispatchMouseEventType,
    MouseButton,
};
use chromiumoxide::page::Page;
use futures::StreamExt;
use std::time::Duration;

fn bid(id: i64) -> BackendNodeId {
    BackendNodeId::new(id)
}

async fn center_of(page: &Page, backend_node_id: i64) -> Result<(f64, f64)> {
    page.execute(ScrollIntoViewIfNeededParams::builder().backend_node_id(bid(backend_node_id)).build())
        .await
        .ok();
    let box_model = page
        .execute(GetBoxModelParams::builder().backend_node_id(bid(backend_node_id)).build())
        .await
        .context("élément introuvable ou sans box model (invisible?)")?;
    let quad = box_model.result.model.content.inner();
    let cx = (quad[0] + quad[2] + quad[4] + quad[6]) / 4.0;
    let cy = (quad[1] + quad[3] + quad[5] + quad[7]) / 4.0;
    Ok((cx, cy))
}

pub async fn click_backend_node(page: &Page, backend_node_id: i64) -> Result<()> {
    let (x, y) = center_of(page, backend_node_id).await?;

    // mouseMoved doit être vu par Chrome avant mousePressed (hover states,
    // listeners mouseenter) — reste séquentiel. mousePressed/mouseReleased
    // en revanche n'ont pas besoin d'attendre l'ACK CDP intermédiaire l'un de
    // l'autre : les deux writes partent sur la même connexion WebSocket, qui
    // garantit l'ordre FIFO d'arrivée. On les émet donc en parallèle
    // (join renvoie dès que les deux réponses sont là, mais Chrome les aura
    // déjà traités dans l'ordre d'émission) plutôt qu'en deux round-trips
    // séquentiels — division par ~1.5-2x du nombre de "réveils" de tâche
    // async attendus par clic.
    page.execute(
        DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseMoved)
            .x(x)
            .y(y)
            .build()
            .unwrap(),
    )
    .await?;

    let pressed = DispatchMouseEventParams::builder()
        .r#type(DispatchMouseEventType::MousePressed)
        .x(x)
        .y(y)
        .button(MouseButton::Left)
        .click_count(1)
        .build()
        .unwrap();
    let released = DispatchMouseEventParams::builder()
        .r#type(DispatchMouseEventType::MouseReleased)
        .x(x)
        .y(y)
        .button(MouseButton::Left)
        .click_count(1)
        .build()
        .unwrap();

    let (r1, r2) = futures::join!(page.execute(pressed), page.execute(released));
    r1?;
    r2?;
    Ok(())
}

pub async fn hover_backend_node(page: &Page, backend_node_id: i64) -> Result<()> {
    let (x, y) = center_of(page, backend_node_id).await?;
    page.execute(
        DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseMoved)
            .x(x)
            .y(y)
            .build()
            .unwrap(),
    )
    .await?;
    Ok(())
}

/// Date, heure, couleur, curseur : ces champs ignorent le texte inséré. Leur valeur est posée d'un bloc, avec
/// les évènements qu'attendent les frameworks. `false` si le champ se remplit au clavier ; erreur, avec le
/// format attendu, si le champ refuse la valeur (jamais un « ok » sans effet).
async fn set_whole_value(page: &Page, backend_node_id: i64, text: &str) -> Result<bool> {
    let value = serde_json::to_string(text.trim())?;
    let js = format!(
        r#"function() {{
            const el = this, v = {value};
            const form = {{ date: 'AAAA-MM-JJ', time: 'HH:MM', 'datetime-local': 'AAAA-MM-JJTHH:MM', month: 'AAAA-MM', week: 'AAAA-Wnn', color: '#rrvvbb', range: 'nombre' }}[el.type];
            if (el.tagName !== 'INPUT' || !form) return '';
            if (el.disabled || el.readOnly) return 'champ verrouillé';
            const set = Object.getOwnPropertyDescriptor(el.ownerDocument.defaultView.HTMLInputElement.prototype, 'value').set;
            const before = el.value;
            set.call(el, v);
            const taken = el.type === 'range' ? v !== '' && Number(el.value) === Number(v) : el.type === 'color' ? el.value === v.toLowerCase() : v === '' || el.value !== '';
            if (!taken) {{ set.call(el, before); return `valeur refusée par le champ (${{el.type}}) : format ${{form}}` + (el.type === 'range' ? `, de ${{el.min || 0}} à ${{el.max || 100}}, pas de ${{el.step || 1}}` : ''); }}
            if (el.value !== before) for (const t of ['input', 'change']) el.dispatchEvent(new Event(t, {{ bubbles: true }}));
            return 'ok';
        }}"#
    );
    let resolved = page.execute(ResolveNodeParams::builder().backend_node_id(bid(backend_node_id)).build()).await?;
    let object_id = resolved.result.object.object_id.clone().context("impossible de résoudre l'objet JS pour ce noeud")?;
    let call = chromiumoxide::cdp::js_protocol::runtime::CallFunctionOnParams::builder()
        .function_declaration(js)
        .object_id(object_id)
        .return_by_value(true)
        .build()
        .unwrap();
    let out = page.execute(call).await?;
    match out.result.result.value.as_ref().and_then(|v| v.as_str()).unwrap_or_default() {
        "" => Ok(false),
        "ok" => Ok(true),
        why => anyhow::bail!("{why}"),
    }
}

pub async fn type_into_backend_node(
    page: &Page,
    backend_node_id: i64,
    text: &str,
    submit: bool,
) -> Result<()> {
    page.execute(FocusParams::builder().backend_node_id(bid(backend_node_id)).build()).await?;

    if set_whole_value(page, backend_node_id, text).await? {
        return Ok(());
    }
    // Un seul aller-retour CDP pour tout le texte (`Input.insertText`) au lieu
    // d'un par caractère : bien plus rapide sur un champ long, et déclenche
    // les évènements `input` que React/Vue écoutent.
    if text.chars().count() > 1 {
        page.execute(chromiumoxide::cdp::browser_protocol::input::InsertTextParams::new(text.to_string())).await?;
    } else {
        for ch in text.chars() {
            page.execute(
                DispatchKeyEventParams::builder()
                    .r#type(DispatchKeyEventType::Char)
                    .text(ch.to_string())
                    .build()
                    .unwrap(),
            )
            .await?;
        }
    }

    if submit {
        page.execute(
            DispatchKeyEventParams::builder()
                .r#type(DispatchKeyEventType::RawKeyDown)
                .windows_virtual_key_code(13)
                .key("Enter")
                .build()
                .unwrap(),
        )
        .await?;
        page.execute(
            DispatchKeyEventParams::builder()
                .r#type(DispatchKeyEventType::KeyUp)
                .windows_virtual_key_code(13)
                .key("Enter")
                .build()
                .unwrap(),
        )
        .await?;
    }
    Ok(())
}

pub async fn select_option_backend_node(page: &Page, backend_node_id: i64, value: &str) -> Result<()> {
    // Cherche l'option par valeur exacte, puis par texte exact, puis par texte
    // contenant (sans casse). Erreur claire (avec les options) si rien ne colle.
    let js = format!(
        "const v = {}; const opts = el.options ? [...el.options] : []; \
         if (!opts.length) throw new Error('pas un <select> natif : clique la liste puis l\\'option'); \
         const t = (o) => o.text.trim().toLowerCase(); const lv = v.trim().toLowerCase(); \
         const o = opts.find(o => o.value === v) || opts.find(o => t(o) === lv) || opts.find(o => t(o).includes(lv)); \
         if (!o) throw new Error('option introuvable: ' + v + ' (options: ' + opts.slice(0, 12).map(o => o.text.trim()).join(' | ') + ')'); \
         el.value = o.value; el.dispatchEvent(new Event('input', {{bubbles:true}})); el.dispatchEvent(new Event('change', {{bubbles:true}}));",
        serde_json::to_string(value)?
    );
    call_on_backend_node(page, backend_node_id, &js).await
}

async fn call_on_backend_node(page: &Page, backend_node_id: i64, js_fn_body: &str) -> Result<()> {
    let resolved = page
        .execute(ResolveNodeParams::builder().backend_node_id(bid(backend_node_id)).build())
        .await?;
    let object_id = resolved
        .result
        .object
        .object_id
        .clone()
        .context("impossible de résoudre l'objet JS pour ce noeud")?;
    page.execute(
        chromiumoxide::cdp::js_protocol::runtime::CallFunctionOnParams::builder()
            .function_declaration(format!("function() {{ const el = this; {js_fn_body} }}"))
            .object_id(object_id)
            .build()
            .unwrap(),
    )
    .await
    .and_then(|r| match r.result.exception_details {
        // une exception levée dans le JS ne remonte pas comme erreur CDP
        Some(d) => Err(chromiumoxide::error::CdpError::msg(
            d.exception.as_ref().and_then(|e| e.description.clone()).unwrap_or(d.text),
        )),
        None => Ok(()),
    })?;
    Ok(())
}

pub(crate) fn is_ref(s: &str) -> bool {
    let t = s.trim().trim_start_matches('[').trim_end_matches(']');
    t.len() > 1 && t.starts_with('e') && t[1..].chars().all(|c| c.is_ascii_digit())
}

const FIELD_ROLES: &[&str] =
    &["textbox", "searchbox", "combobox", "listbox", "checkbox", "radio", "switch", "spinbutton", "slider", "date", "datetime", "inputtime", "colorwell"];

/// Cible d'un champ : une ref (`e12`) ou un libellé (`Prénom`, ou
/// `Question > Option` pour départager des options identiques).
async fn resolve_field(
    nodes: &[crate::raw_ax::RawAxNode],
    refs: &mut crate::refs::PageRefs,
    page: &Page,
    key: &str,
    roles: &[&'static str],
) -> Result<(i64, String, bool, String)> {
    if is_ref(key) {
        let id = crate::resolve_ref(page, key).await?;
        let node = nodes.iter().find(|n| n.backend_dom_node_id == Some(id));
        let role = node.map(|n| n.role.clone()).unwrap_or_default();
        let checked = node.map_or(false, |n| n.state_flags.contains(&"checked"));
        let name = node.map(|n| n.name.clone()).unwrap_or_default();
        return Ok((id, role, checked, name));
    }
    let (ctx, name) = match key.split_once('>') {
        Some((c, n)) => (Some(c.trim().to_string()), n.trim().to_string()),
        None => (None, key.trim().to_string()),
    };
    let hits = crate::lens::find(nodes, refs, &name, 12, None, roles);
    let nname = crate::lens::norm(&name);
    let exact: Vec<&crate::lens::Hit> = hits.iter().filter(|h| crate::lens::norm(&h.name) == nname).collect();
    let pool: Vec<&crate::lens::Hit> = if exact.is_empty() { hits.iter().collect() } else { exact };
    let pick = match &ctx {
        Some(c) => {
            let nc = crate::lens::norm(c);
            pool.iter().find(|h| crate::lens::norm(&h.ctx).contains(&nc)).copied()
        }
        None => {
            if pool.len() > 1 && pool.iter().all(|h| crate::lens::norm(&h.name) == nname) {
                let ctxs: Vec<String> = pool.iter().take(4).map(|h| h.ctx.clone()).collect();
                anyhow::bail!(
                    "'{key}' ambigu ({} cibles) : écris « Question > {name} » (contextes: {})",
                    pool.len(),
                    ctxs.join(" | ")
                );
            }
            pool.first().copied()
        }
    };
    let h = pick.ok_or_else(|| anyhow::anyhow!("champ '{key}' introuvable (essaie browser_find)"))?;
    Ok((h.backend, h.role.clone(), h.checked, h.name.clone()))
}

/// Remplit des champs désignés par ref OU par libellé : texte → saisie
/// (remplace le contenu), liste → option choisie, case/radio/interrupteur →
/// coché si la valeur est vraie (oui, true, 1, on), décoché sinon.
pub async fn fill_form(page: &Page, fields: &[FieldValue], diff_only: bool) -> Result<String> {
    let nodes = crate::snapshot::fetch_nodes(page).await?;
    let target = page.target_id().inner().to_string();
    let mut refs = crate::refs::take(&target).await;
    let mark = crate::effects::mark(page).await;
    let mut errs = Vec::new();
    for f in fields {
        let outcome: Result<()> = async {
            let (id, role, checked, _) = resolve_field(&nodes, &mut refs, page, &f.r#ref, FIELD_ROLES).await?;
            match role.as_str() {
                "checkbox" | "radio" | "switch" | "menuitemcheckbox" | "menuitemradio" => {
                    let v = f.value.trim().to_lowercase();
                    let want = !matches!(v.as_str(), "false" | "non" | "no" | "0" | "off" | "décoché" | "decoche" | "");
                    if want != checked {
                        click_backend_node(page, id).await?;
                    }
                    Ok(())
                }
                "combobox" | "listbox" => select_option_backend_node(page, id, &f.value).await,
                _ => {
                    page.execute(FocusParams::builder().backend_node_id(bid(id)).build()).await?;
                    press_key(page, "Control+a", None).await?;
                    type_into_backend_node(page, id, &f.value, false).await
                }
            }
        }
        .await;
        if let Err(e) = outcome {
            errs.push(format!("{}: {e}", f.r#ref));
        }
    }
    crate::refs::put(&target, refs).await;
    crate::effects::settle(page, &mark).await;
    let snapshot = crate::snapshot::capture_with_diff(page, diff_only).await?;
    let fx = crate::effects::collect(page, &mark).await;
    let head = if errs.is_empty() {
        format!("ok {} champs", fields.len())
    } else {
        format!("ERR {} sur {} : {}", errs.len(), fields.len(), errs.join(" ; "))
    };
    Ok(format!("{head}\n{}{}", snapshot.to_text(), fx.to_text()))
}

/// Capture prête à être renvoyée comme image MCP.
pub struct Shot {
    pub b64: String,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

/// Capture réduite : JPEG, largeur plafonnée (`max_width`, 1024 par défaut côté
/// serveur) — un écran 1920×1080 en PNG base64 coûte des dizaines de milliers
/// de jetons, la même vue réduite en JPEG en coûte moins d'un millier.
pub async fn screenshot(
    page: &Page,
    r#ref: Option<&str>,
    full_page: bool,
    max_width: u32,
    quality: u8,
    png: bool,
) -> Result<Shot> {
    use chromiumoxide::cdp::browser_protocol::page::{
        CaptureScreenshotFormat, CaptureScreenshotParams, GetLayoutMetricsParams, Viewport,
    };
    let metrics = page.execute(GetLayoutMetricsParams::default()).await?;
    let vv = &metrics.result.css_visual_viewport;
    let (x, y, w, h, beyond) = if let Some(r) = r#ref {
        let backend_id = crate::resolve_ref(page, r).await?;
        page.execute(ScrollIntoViewIfNeededParams::builder().backend_node_id(bid(backend_id)).build())
            .await
            .ok();
        let box_model = page
            .execute(GetBoxModelParams::builder().backend_node_id(bid(backend_id)).build())
            .await?;
        let quad = box_model.result.model.content.inner();
        let qx = quad[0].min(quad[2]).min(quad[4]).min(quad[6]);
        let qy = quad[1].min(quad[3]).min(quad[5]).min(quad[7]);
        let qw = quad[0].max(quad[2]).max(quad[4]).max(quad[6]) - qx;
        let qh = quad[1].max(quad[3]).max(quad[5]).max(quad[7]) - qy;
        // les coordonnées du modèle de boîte sont relatives au viewport
        (qx + vv.page_x, qy + vv.page_y, qw.max(1.0), qh.max(1.0), false)
    } else if full_page {
        let c = &metrics.result.css_content_size;
        (0.0, 0.0, c.width, c.height.min(16000.0), true)
    } else {
        (vv.page_x, vv.page_y, vv.client_width, vv.client_height, false)
    };
    let scale = if w > max_width as f64 { max_width as f64 / w } else { 1.0 };
    let (format, mime) = if png {
        (CaptureScreenshotFormat::Png, "image/png")
    } else {
        (CaptureScreenshotFormat::Jpeg, "image/jpeg")
    };
    let mut params = CaptureScreenshotParams::builder()
        .format(format)
        .clip(Viewport { x, y, width: w, height: h, scale })
        .capture_beyond_viewport(beyond || r#ref.is_some());
    if !png {
        params = params.quality(quality.clamp(20, 95) as i64);
    }
    let res = page.execute(params.build()).await?;
    let b64: String = AsRef::<str>::as_ref(&res.result.data).to_string();
    Ok(Shot { b64, mime, width: (w * scale).round() as u32, height: (h * scale).round() as u32 })
}

/// Attend que la page se stabilise après une action (état de chargement,
/// taille du texte, nombre d'éléments identiques sur deux mesures de suite).
/// Remplace un délai fixe : sort dès que stable, plafonné par `max_ms`.
pub async fn settle(page: &Page, max_ms: u64) {
    let start = tokio::time::Instant::now();
    let mut last = String::new();
    let mut stable = 0;
    while start.elapsed() < Duration::from_millis(max_ms) {
        let cur: String = match page
            .evaluate("document.readyState+'|'+(document.body?document.body.innerText.length:0)+'|'+document.getElementsByTagName('*').length")
            .await
        {
            Ok(v) => v.into_value::<String>().unwrap_or_default(),
            Err(_) => break,
        };
        if cur == last && cur.starts_with("complete") {
            stable += 1;
            if stable >= 2 {
                break;
            }
        } else {
            stable = 0;
            last = cur;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

/// Vérifie que la ref désigne toujours un élément réellement rendu et
/// visible : `resolve_ref` seul ne garantit que la présence de la ref dans le
/// registre en mémoire (issu du dernier snapshot), pas que l'élément existe
/// encore dans le DOM à l'instant présent — un `GetBoxModel` qui réussit est
/// un signal beaucoup plus fort (l'élément a une géométrie concrète, donc il
/// est rendu). Best-effort : toute erreur (ref inconnue, élément détaché,
/// pas encore rendu) est traitée comme "pas encore satisfait", pas comme un
/// échec fatal de l'attente.
async fn ref_is_visible(page: &Page, r: &str) -> bool {
    let Ok(backend_id) = crate::resolve_ref(page, r).await else { return false };
    page.execute(GetBoxModelParams::builder().backend_node_id(bid(backend_id)).build())
        .await
        .is_ok()
}

/// Le texte est-il AFFICHÉ ? Lire le HTML brut répondait oui pour un mot présent dans un script, et jamais
/// pour « R&D » (écrit `R&amp;D`).
pub async fn text_visible(page: &Page, text: &str) -> bool {
    let Ok(want) = serde_json::to_string(text) else { return false };
    let js = format!(
        "(()=>{{const n=s=>s.replace(/\\s+/g,' ').trim().toLowerCase();const w=n({want});\
         const seen=d=>n(d.body?d.body.innerText:'').includes(w)||n(d.title).includes(w)||\
         [...d.querySelectorAll('input:not([type=password]),textarea')].some(e=>n(e.value||'').includes(w))||\
         [...d.querySelectorAll('iframe')].some(f=>{{try{{return f.getClientRects().length>0&&!!f.contentDocument&&seen(f.contentDocument)}}catch{{return false}}}});\
         return seen(document)}})()"
    );
    page.evaluate(js).await.ok().and_then(|v| v.into_value().ok()).unwrap_or(false)
}

/// Attend qu'un texte apparaisse dans la page (`text`) et/ou qu'une ref
/// désigne un élément visible (`r#ref`) — si les deux sont fournis, les deux
/// doivent être satisfaits. `r#ref` était documenté ("Attendre que cette ref
/// existe/soit visible") depuis la V1 mais jamais réellement câblé jusqu'ici
/// — ni transmis par `server.rs`, ni même accepté par cette fonction, qui ne
/// prenait que `text` en paramètre. Corrigé en V22.
pub async fn wait_for(page: &Page, text: Option<&str>, r#ref: Option<&str>, timeout_ms: u64) -> Result<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let text_ok = match text {
            Some(t) => text_visible(page, t).await,
            None => true,
        };
        let ref_ok = match r#ref {
            Some(r) => ref_is_visible(page, r).await,
            None => true,
        };
        if text_ok && ref_ok {
            settle(page, 400).await;
            let snapshot = crate::snapshot::capture_with_diff(page, true).await?;
            return Ok(format!("ok\n{}", snapshot.to_text()));
        }
        if tokio::time::Instant::now() >= deadline {
            let snapshot = crate::snapshot::capture_with_diff(page, true).await?;
            return Ok(format!("TIMEOUT après {timeout_ms} ms (condition non remplie)\n{}", snapshot.to_text()));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Message d'erreur lisible sur une exception JS levée par `expression`,
/// plutôt que le `Debug` brut de `ExceptionDetails` (bruit technique :
/// `exception_id`, `script_id`, `stack_trace` complète) qui remontait
/// jusqu'ici tel quel côté agent. Même pattern d'extraction que
/// `spawn_exception_listener` (observers.rs), qui gère le cas symétrique
/// (exception non catchée dans la page, pas dans une expression évaluée).
fn format_js_exception(err: &chromiumoxide::error::CdpError) -> Option<String> {
    let chromiumoxide::error::CdpError::JavascriptException(details) = err else {
        return None;
    };
    let message = details
        .exception
        .as_ref()
        .and_then(|e| e.description.clone())
        .unwrap_or_else(|| details.text.clone());
    let location = details
        .url
        .as_ref()
        .map(|u| format!(" ({u}:{}:{})", details.line_number, details.column_number))
        .unwrap_or_default();
    Some(format!("{message}{location}"))
}

pub async fn evaluate(page: &Page, expression: &str) -> Result<String> {
    let result = match page.evaluate(expression).await {
        Ok(r) => r,
        Err(e) => {
            if let Some(msg) = format_js_exception(&e) {
                anyhow::bail!("l'expression a levé une exception: {msg}");
            }
            return Err(e.into());
        }
    };
    let value = result.value().cloned().unwrap_or(serde_json::Value::Null);
    // valeur brute : une chaîne telle quelle, le reste en JSON compact (plus de
    // double échappement {"value_json":"…"} qui coûtait des jetons pour rien)
    Ok(match value {
        serde_json::Value::String(t) => t,
        serde_json::Value::Null => "null".to_string(),
        v => v.to_string(),
    })
}

/// Lit les Core Web Vitals de la page active. LCP et CLS viennent de
/// `window.__spectraVitals`, alimenté en continu par un `PerformanceObserver`
/// posé avant même le premier chargement (voir observers::install_vitals_observer
/// — poser l'observer après coup via `performance.getEntriesByType` ne
/// retourne quasi jamais l'entrée LCP en pratique, elle n'est peuplée que si
/// un observer bufferisé tournait déjà). FCP et TTFB, eux, restent lisibles
/// après coup sans piège: ce sont des entrées `navigation`/`paint` classiques
/// que Chrome conserve dans le buffer de performance par défaut.
pub async fn performance_metrics(page: &Page) -> Result<serde_json::Value> {
    let script = r#"
        (function() {
            const result = {
                lcp_ms: null, cls: 0, fcp_ms: null, ttfb_ms: null,
                lcp_error: null, cls_error: null,
            };
            const vitals = window.__spectraVitals;
            if (vitals) {
                result.lcp_ms = vitals.lcp > 0 ? Math.round(vitals.lcp) : null;
                result.cls = Math.round(vitals.cls * 1000) / 1000;
                result.lcp_error = vitals.lcpError || null;
                result.cls_error = vitals.clsError || null;
            } else {
                result.lcp_error = "observer non installé (page ouverte avant l'activation de Spectra ?)";
            }

            const nav = performance.getEntriesByType('navigation')[0];
            if (nav) result.ttfb_ms = Math.round(nav.responseStart - nav.requestStart);

            const fcpEntry = performance.getEntriesByType('paint').find(e => e.name === 'first-contentful-paint');
            if (fcpEntry) result.fcp_ms = Math.round(fcpEntry.startTime);

            return result;
        })()
    "#;
    let result = page.evaluate(script).await?;
    Ok(result.value().cloned().unwrap_or(serde_json::Value::Null))
}

pub async fn upload_files(page: &Page, backend_node_id: i64, paths: &[String]) -> Result<()> {
    page.execute(
        SetFileInputFilesParams::builder()
            .backend_node_id(bid(backend_node_id))
            .files(paths.to_vec())
            .build()
            .unwrap(),
    )
    .await?;
    Ok(())
}

const WEB_STORAGE_SNAPSHOT_JS: &str = r#"
    (function() {
        const local = {};
        for (let i = 0; i < localStorage.length; i++) { const k = localStorage.key(i); local[k] = localStorage.getItem(k); }
        const session = {};
        for (let i = 0; i < sessionStorage.length; i++) { const k = sessionStorage.key(i); session[k] = sessionStorage.getItem(k); }
        return { origin: location.origin, local_storage: local, session_storage: session };
    })()
"#;

/// Exporte cookies + localStorage + sessionStorage de la page active — pensé
/// pour être réinjecté par `import_storage_state` dans une session future
/// (même navigateur ou non) sans repasser par un flow de login complet.
/// C'est le plus gros levier d'économie de tokens/temps disponible sur une
/// appli authentifiée : sans ça, chaque nouvelle session doit re-remplir un
/// formulaire de login (plusieurs tools : snapshot, type×2, click, wait_for)
/// à chaque fois qu'un test recommence à froid.
///
/// localStorage/sessionStorage sont scopés à l'origine courante (comportement
/// natif du navigateur, pas une limitation Spectra) — un seul objet "origins"
/// est retourné ici, celui de la page active au moment de l'appel. Pour une
/// appli multi-origine (ex: SSO sur un domaine séparé), exporter séparément
/// depuis chaque origine pertinente.
pub async fn export_storage_state(page: &Page) -> Result<serde_json::Value> {
    let cookies = page.get_cookies().await?;
    let cookies_json: Vec<serde_json::Value> = cookies
        .iter()
        .map(|c| {
            serde_json::json!({
                "name": c.name,
                "value": c.value,
                "domain": c.domain,
                "path": c.path,
                "expires": c.expires,
                "http_only": c.http_only,
                "secure": c.secure,
                "session": c.session,
                "same_site": c.same_site.as_ref().map(|s| s.as_ref().to_string()),
            })
        })
        .collect();

    let web_storage = page.evaluate(WEB_STORAGE_SNAPSHOT_JS).await?.value().cloned().unwrap_or_else(|| serde_json::json!({}));

    Ok(serde_json::json!({ "cookies": cookies_json, "origins": [web_storage] }))
}

/// Réinjecte un état produit par `export_storage_state`. Les cookies sont
/// posés via CDP directement (pas besoin d'être déjà sur la bonne origine :
/// `domain`/`path` explicites suffisent à les scoper correctement, chromiumoxide
/// ne s'en sert de l'URL de la page courante que comme repli de validation).
/// localStorage/sessionStorage, eux, sont intrinsèquement scopés à l'origine
/// courante du navigateur — **l'appelant doit avoir déjà navigué vers
/// l'origine cible** avant d'appeler cette fonction pour qu'ils prennent
/// effet (même contrainte que `storageState` de Playwright), sinon ils sont
/// silencieusement posés sur la mauvaise origine (ou perdus dès la prochaine
/// navigation). Documenté dans la description du tool plutôt que découvert
/// à l'usage.
pub async fn import_storage_state(page: &Page, state: &serde_json::Value) -> Result<serde_json::Value> {
    use chromiumoxide::cdp::browser_protocol::network::{CookieParam, CookieSameSite, TimeSinceEpoch};

    let mut imported_cookies = 0usize;
    if let Some(cookies) = state.get("cookies").and_then(|v| v.as_array()) {
        let mut params = Vec::new();
        for c in cookies {
            let name = c.get("name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let value = c.get("value").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            if name.is_empty() {
                continue;
            }
            let mut p = CookieParam::new(name, value);
            p.domain = c.get("domain").and_then(|v| v.as_str()).map(|s| s.to_string());
            p.path = c.get("path").and_then(|v| v.as_str()).map(|s| s.to_string());
            p.secure = c.get("secure").and_then(|v| v.as_bool());
            p.http_only = c.get("http_only").and_then(|v| v.as_bool());
            p.same_site = c.get("same_site").and_then(|v| v.as_str()).and_then(|s| match s.to_lowercase().as_str() {
                "strict" => Some(CookieSameSite::Strict),
                "lax" => Some(CookieSameSite::Lax),
                "none" => Some(CookieSameSite::None),
                _ => None,
            });
            if let Some(exp) = c.get("expires").and_then(|v| v.as_f64()) {
                if exp > 0.0 {
                    p.expires = Some(TimeSinceEpoch::new(exp));
                }
            }
            params.push(p);
        }
        imported_cookies = params.len();
        if !params.is_empty() {
            page.set_cookies(params).await?;
        }
    }

    let mut web_storage_applied = false;
    if let Some(first_origin) = state.get("origins").and_then(|v| v.as_array()).and_then(|a| a.first()) {
        let local = first_origin.get("local_storage").cloned().unwrap_or_else(|| serde_json::json!({}));
        let session = first_origin.get("session_storage").cloned().unwrap_or_else(|| serde_json::json!({}));
        let js = format!(
            "(function() {{ const l = {}; Object.entries(l).forEach(([k, v]) => localStorage.setItem(k, v)); \
             const s = {}; Object.entries(s).forEach(([k, v]) => sessionStorage.setItem(k, v)); return true; }})()",
            serde_json::to_string(&local)?,
            serde_json::to_string(&session)?
        );
        page.evaluate(js).await?;
        web_storage_applied = true;
    }

    Ok(serde_json::json!({ "imported_cookies": imported_cookies, "web_storage_applied": web_storage_applied }))
}

/// Glisser-déposer d'un élément vers un autre (ex: réordonner une liste,
/// déplacer une carte kanban). Composé à partir des mêmes primitives
/// `Input.dispatchMouseEvent` que `click_backend_node`, mais avec plusieurs
/// `mouseMoved` intermédiaires entre départ et arrivée plutôt qu'un
/// téléportation directe : beaucoup de librairies DnD JS (dnd-kit, react-dnd,
/// sortablejs...) arment leurs capteurs de pointeur sur un vrai déplacement
/// progressif (delta de plusieurs événements `pointermove`/`mousemove`) et
/// ignorent un unique saut position A → position B, qui ne déclenche jamais
/// leur logique de drag. `steps` (5 par défaut) est un compromis empirique :
/// suffisant pour armer ces capteurs sans multiplier inutilement les
/// round-trips CDP sur un simple `<input type=range>` natif qui n'en a pas besoin.
pub async fn drag_and_drop(
    page: &Page,
    from_ref: &str,
    to_ref: &str,
    steps: u32,
    diff_only: bool,
) -> Result<String> {
    let mark = crate::effects::mark(page).await;
    let source_backend_id = crate::resolve_spot(page, from_ref).await?;
    let target_backend_id = crate::resolve_spot(page, to_ref).await?;

    let (sx, sy) = center_of(page, source_backend_id).await?;
    let (tx, ty) = center_of(page, target_backend_id).await?;

    // Un élément `draggable` lance un glisser HTML5, que la souris émulée ne mène pas au bout : Chrome nous le
    // confie et on le termine avec ses propres évènements. Les autres glissers (curseurs, dnd-kit) restent à la souris.
    let mut started = page.event_listener::<EventDragIntercepted>().await?;
    let intercept = page.execute(SetInterceptDragsParams::new(true)).await.is_ok();
    let moved = drag_path(page, (sx, sy), (tx, ty), steps, &mut started).await;
    if intercept {
        let _ = page.execute(SetInterceptDragsParams::new(false)).await;
    }
    moved?;

    crate::effects::settle(page, &mark).await;
    let snapshot = crate::snapshot::capture_with_diff(page, diff_only).await?;
    Ok(format!("ok\n{}{}", snapshot.to_text(), crate::effects::collect(page, &mark).await.to_text()))
}

async fn drag_path(
    page: &Page,
    (sx, sy): (f64, f64),
    (tx, ty): (f64, f64),
    steps: u32,
    started: &mut chromiumoxide::listeners::EventStream<EventDragIntercepted>,
) -> Result<()> {
    page.execute(
        DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseMoved)
            .x(sx)
            .y(sy)
            .build()
            .unwrap(),
    )
    .await?;
    page.execute(
        DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MousePressed)
            .x(sx)
            .y(sy)
            .button(MouseButton::Left)
            .click_count(1)
            .build()
            .unwrap(),
    )
    .await?;

    let steps = steps.max(1);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let x = sx + (tx - sx) * t;
        let y = sy + (ty - sy) * t;
        page.execute(
            DispatchMouseEventParams::builder()
                .r#type(DispatchMouseEventType::MouseMoved)
                .x(x)
                .y(y)
                .button(MouseButton::Left)
                .buttons(1)
                .build()
                .unwrap(),
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if let Ok(Some(drag)) = tokio::time::timeout(Duration::from_millis(30), started.next()).await {
        for kind in [DispatchDragEventType::DragEnter, DispatchDragEventType::DragOver, DispatchDragEventType::Drop] {
            page.execute(DispatchDragEventParams::new(kind, tx, ty, drag.data.clone())).await?;
        }
    }

    page.execute(
        DispatchMouseEventParams::builder()
            .r#type(DispatchMouseEventType::MouseReleased)
            .x(tx)
            .y(ty)
            .button(MouseButton::Left)
            .click_count(1)
            .build()
            .unwrap(),
    )
    .await?;

    Ok(())
}

// ───────────────────────── clavier et défilement ─────────────────────────

/// (key, code, virtualKeyCode) d'une touche nommée ou d'un caractère.
fn key_def(name: &str) -> Option<(String, String, i64)> {
    let fixed = |k: &str, c: &str, vk: i64| Some((k.to_string(), c.to_string(), vk));
    match name {
        "Enter" | "Return" => fixed("Enter", "Enter", 13),
        "Escape" | "Esc" => fixed("Escape", "Escape", 27),
        "Tab" => fixed("Tab", "Tab", 9),
        "Backspace" => fixed("Backspace", "Backspace", 8),
        "Delete" | "Del" => fixed("Delete", "Delete", 46),
        "ArrowUp" | "Up" => fixed("ArrowUp", "ArrowUp", 38),
        "ArrowDown" | "Down" => fixed("ArrowDown", "ArrowDown", 40),
        "ArrowLeft" | "Left" => fixed("ArrowLeft", "ArrowLeft", 37),
        "ArrowRight" | "Right" => fixed("ArrowRight", "ArrowRight", 39),
        "Home" => fixed("Home", "Home", 36),
        "End" => fixed("End", "End", 35),
        "PageUp" => fixed("PageUp", "PageUp", 33),
        "PageDown" => fixed("PageDown", "PageDown", 34),
        "Space" | " " => fixed(" ", "Space", 32),
        n if n.len() >= 2 && n.starts_with('F') && n[1..].parse::<i64>().map_or(false, |x| (1..=12).contains(&x)) => {
            let x: i64 = n[1..].parse().unwrap();
            Some((n.to_string(), n.to_string(), 111 + x))
        }
        n if n.chars().count() == 1 => {
            let c = n.chars().next().unwrap();
            if c.is_ascii_alphabetic() {
                let u = c.to_ascii_uppercase();
                Some((c.to_string(), format!("Key{u}"), u as i64))
            } else if c.is_ascii_digit() {
                Some((c.to_string(), format!("Digit{c}"), c as i64))
            } else {
                Some((c.to_string(), String::new(), c as i64))
            }
        }
        _ => None,
    }
}

/// Appuie une touche ou combinaison (`Control+a`, `Shift+Tab`, `Enter`…),
/// après avoir éventuellement donné le focus à un élément.
pub async fn press_key(page: &Page, combo: &str, focus_ref: Option<&str>) -> Result<()> {
    if let Some(r) = focus_ref {
        let id = crate::resolve_ref(page, r).await?;
        page.execute(FocusParams::builder().backend_node_id(bid(id)).build()).await?;
    }
    let mut modifiers = 0i64;
    let mut main: Option<&str> = None;
    for part in combo.split('+') {
        let part = part.trim();
        match part {
            "Alt" | "Option" => modifiers |= 1,
            "Control" | "Ctrl" => modifiers |= 2,
            "Meta" | "Cmd" | "Command" => modifiers |= 4,
            "Shift" => modifiers |= 8,
            "" => {}
            other => main = Some(other),
        }
    }
    let main = main.ok_or_else(|| anyhow::anyhow!("touche manquante dans '{combo}'"))?;
    let (key, code, vk) = key_def(main).ok_or_else(|| anyhow::anyhow!("touche inconnue: '{main}'"))?;
    let printable = key.chars().count() == 1 && modifiers & (1 | 2 | 4) == 0;
    let mut down = DispatchKeyEventParams::builder()
        .r#type(if printable { DispatchKeyEventType::KeyDown } else { DispatchKeyEventType::RawKeyDown })
        .key(key.clone())
        .code(code.clone())
        .windows_virtual_key_code(vk)
        .native_virtual_key_code(vk)
        .modifiers(modifiers);
    if printable {
        down = down.text(key.clone());
    }
    page.execute(down.build().unwrap()).await?;
    page.execute(
        DispatchKeyEventParams::builder()
            .r#type(DispatchKeyEventType::KeyUp)
            .key(key)
            .code(code)
            .windows_virtual_key_code(vk)
            .native_virtual_key_code(vk)
            .modifiers(modifiers)
            .build()
            .unwrap(),
    )
    .await?;
    Ok(())
}

/// Fait défiler la page (ou amène un élément dans la vue). Renvoie la position
/// `y/max`.
pub async fn scroll(page: &Page, direction: &str, amount: Option<i64>, focus_ref: Option<&str>) -> Result<String> {
    if let Some(r) = focus_ref {
        let id = crate::resolve_ref(page, r).await?;
        page.execute(ScrollIntoViewIfNeededParams::builder().backend_node_id(bid(id)).build()).await?;
    } else {
        let js = match (direction, amount) {
            ("top", _) => "window.scrollTo(0,0)".to_string(),
            ("bottom", _) => "window.scrollTo(0,document.documentElement.scrollHeight)".to_string(),
            ("up", Some(a)) => format!("window.scrollBy(0,-{})", a.abs()),
            ("up", None) => "window.scrollBy(0,-window.innerHeight*0.9)".to_string(),
            (_, Some(a)) => format!("window.scrollBy(0,{a})"),
            (_, None) => "window.scrollBy(0,window.innerHeight*0.9)".to_string(),
        };
        page.evaluate(js).await?;
    }
    settle(page, 500).await;
    let pos: String = page
        .evaluate("Math.round(window.scrollY)+'/'+Math.max(0,Math.round(document.documentElement.scrollHeight-window.innerHeight))")
        .await?
        .into_value()
        .unwrap_or_default();
    Ok(pos)
}

/// Rôles cliquables pour la recherche par libellé.
pub const CLICK_ROLES: &[&str] = &[
    "button", "link", "tab", "menuitem", "menuitemcheckbox", "menuitemradio", "option", "checkbox", "radio", "switch",
    "treeitem", "combobox", "textbox", "searchbox", "listbox", "spinbutton", "slider", "date", "datetime", "inputtime", "colorwell",
];

/// Résout un libellé (`Valider`, `Question > Option`) en élément : (backend id, rôle, coché).
/// `role` restreint la recherche (rôle enregistré) ; sans résultat on retente sans restriction.
pub async fn resolve_label(page: &Page, key: &str, role: Option<&str>) -> Result<(i64, String, bool, String)> {
    let nodes = crate::snapshot::fetch_nodes(page).await?;
    let target = page.target_id().inner().to_string();
    let mut refs = crate::refs::take(&target).await;
    let mut out = Err(anyhow::anyhow!("introuvable"));
    if let Some(r) = role.filter(|r| !r.is_empty()) {
        if let Some(rs) = CLICK_ROLES.iter().find(|x| **x == r) {
            out = resolve_field(&nodes, &mut refs, page, key, &[rs]).await;
        }
    }
    if out.is_err() {
        out = resolve_field(&nodes, &mut refs, page, key, CLICK_ROLES).await;
    }
    crate::refs::put(&target, refs).await;
    out
}

/// Candidats proches d'un libellé introuvable (pour réparer une recette).
pub async fn near_label(page: &Page, name: &str, limit: usize) -> Vec<String> {
    let Ok(nodes) = crate::snapshot::fetch_nodes(page).await else { return Vec::new() };
    let target = page.target_id().inner().to_string();
    let mut refs = crate::refs::take(&target).await;
    let hits = crate::lens::find(&nodes, &mut refs, name, limit, None, CLICK_ROLES);
    crate::refs::put(&target, refs).await;
    hits.into_iter().map(|h| h.text).collect()
}
