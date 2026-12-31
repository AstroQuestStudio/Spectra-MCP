use crate::console::{self, EntryExtra, EntryKind, SharedConsoleBuffer, StackFrame};
use crate::network::{self, SharedNetworkBuffer};
use chromiumoxide::cdp::browser_protocol::fetch::{
    ContinueRequestParams, EnableParams as FetchEnableParams, EventRequestPaused, FailRequestParams, HeaderEntry, RequestPattern,
};
use chromiumoxide::cdp::browser_protocol::network::{
    EnableParams as NetworkEnableParams, ErrorReason, EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent, EventResponseReceived,
    EventWebSocketFrameReceived, ResourceType,
};
use chromiumoxide::cdp::browser_protocol::page::{
    EnableParams as PageEnableParams, EventJavascriptDialogClosed, EventJavascriptDialogOpening, HandleJavaScriptDialogParams,
};
use chromiumoxide::cdp::js_protocol::runtime::{
    CallFrame, EnableParams as RuntimeEnableParams, EventConsoleApiCalled, EventExceptionThrown, StackTrace,
};
use chromiumoxide::page::Page;
use futures::StreamExt;
use std::collections::HashMap;
use std::sync::OnceLock;
use tokio::sync::Mutex as AsyncMutex;

struct PageObservers {
    console: SharedConsoleBuffer,
    network: SharedNetworkBuffer,
}

static REGISTRY: OnceLock<AsyncMutex<HashMap<String, PageObservers>>> = OnceLock::new();

fn registry() -> &'static AsyncMutex<HashMap<String, PageObservers>> {
    REGISTRY.get_or_init(|| AsyncMutex::new(HashMap::new()))
}

/// Oublie les journaux d'une page fermée (les tâches d'écoute s'arrêtent d'elles-mêmes : leur flux se ferme
/// avec la cible Chrome).
pub async fn forget(target: &str) {
    registry().lock().await.remove(target);
    if let Ok(mut b) = blocked_registry().lock() {
        b.remove(target);
    }
}

pub async fn tracked_pages() -> usize {
    registry().lock().await.len()
}

/// Active `Runtime.enable` + `Network.enable` + `Page.enable` sur la page et
/// démarre les tâches de fond qui accumulent les messages console, requêtes
/// réseau et dialogs JS dans des buffers/journal dédiés (dédupliqués,
/// capacité bornée pour console/réseau). Idempotent : n'active qu'une fois
/// par page (target_id), les appels suivants sont des no-ops.
pub async fn ensure_observing(page: &Page, project_key: &str) -> anyhow::Result<()> {
    let target = page.target_id().inner().to_string();
    {
        let reg = registry().lock().await;
        if reg.contains_key(&target) {
            return Ok(());
        }
    }

    let console_buf = console::new_shared();
    let network_buf = network::new_shared();

    // Le garde réseau passe AVANT tout : aucune navigation ne doit partir sans lui.
    spawn_net_guard(page).await;
    page.execute(RuntimeEnableParams::default()).await.ok();
    page.execute(NetworkEnableParams::default()).await.ok();
    page.execute(PageEnableParams::default()).await.ok();

    spawn_console_listener(page, console_buf.clone()).await;
    spawn_exception_listener(page, console_buf.clone()).await;
    spawn_network_listeners(page, network_buf.clone()).await;
    spawn_hmr_listener(page).await;
    spawn_dialog_listener(page, project_key.to_string()).await;
    install_vitals_observer(page).await;

    let mut reg = registry().lock().await;
    reg.insert(target, PageObservers { console: console_buf, network: network_buf });
    Ok(())
}

pub async fn console_buffer_for(page: &Page) -> Option<SharedConsoleBuffer> {
    let target = page.target_id().inner().to_string();
    registry().lock().await.get(&target).map(|o| o.console.clone())
}

pub async fn network_buffer_for(page: &Page) -> Option<SharedNetworkBuffer> {
    let target = page.target_id().inner().to_string();
    registry().lock().await.get(&target).map(|o| o.network.clone())
}

fn frames_of(st: &StackTrace) -> Vec<StackFrame> {
    st.call_frames.iter().take(console::MAX_FRAMES).map(frame_of).collect()
}

/// CDP donne des numéros à base 0 : le format Spectra est à base 1 (voir `StackFrame`).
fn frame_of(f: &CallFrame) -> StackFrame {
    StackFrame {
        function: f.function_name.clone(),
        url: f.url.clone(),
        line: (f.line_number.max(0) as u32).saturating_add(1),
        column: (f.column_number.max(0) as u32).saturating_add(1),
    }
}

async fn spawn_console_listener(page: &Page, buf: SharedConsoleBuffer) {
    if let Ok(mut stream) = page.event_listener::<EventConsoleApiCalled>().await {
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let kind = format!("{:?}", event.r#type).to_lowercase();
                let raw = event
                    .args
                    .iter()
                    .filter_map(|a| {
                        a.value
                            .as_ref()
                            .and_then(|v| v.as_str().map(|s| s.to_string()))
                            .or_else(|| a.description.clone())
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                // `console.error(err)` : la pile utile est celle de l'erreur (dans sa description), sinon le point d'appel
                let mut frames = console::parse_stack_text(&raw);
                let text = if frames.is_empty() { raw } else { console::message_without_stack(&raw) };
                if frames.is_empty() {
                    if let Some(st) = event.stack_trace.as_ref() {
                        frames = frames_of(st);
                    }
                }
                buf.lock().await.push_with(&kind, text, EntryExtra { kind: Some(EntryKind::Console), stack: frames });
            }
        });
    }
}

/// Capture les exceptions JS non catchées et rejections de promesses non
/// gérées (CDP les signale toutes deux via `Runtime.exceptionThrown`, sans
/// distinction d'événement — le texte contient "Uncaught (in promise)" pour
/// le second cas). Poussées dans le même buffer console au niveau "error", avec leur PILE structurée
/// (fonction, url, ligne, colonne) : c'est ce que `cortex trace` relie au code source.
async fn spawn_exception_listener(page: &Page, buf: SharedConsoleBuffer) {
    if let Ok(mut stream) = page.event_listener::<EventExceptionThrown>().await {
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let details = &event.exception_details;
                let desc = details.exception.as_ref().and_then(|e| e.description.clone());
                let promise = details.text.contains("(in promise)");
                let message = match &desc {
                    Some(d) => console::message_without_stack(d),
                    None => details.text.clone(),
                };
                let message = if promise && !message.contains("(in promise)") { format!("{} {message}", details.text) } else { message };
                let mut frames: Vec<StackFrame> = details.stack_trace.as_ref().map(frames_of).unwrap_or_default();
                if frames.is_empty() {
                    if let Some(d) = &desc {
                        frames = console::parse_stack_text(d);
                    }
                }
                if frames.is_empty() {
                    if let Some(u) = details.url.as_ref() {
                        frames.push(StackFrame {
                            function: String::new(),
                            url: u.clone(),
                            line: (details.line_number.max(0) as u32).saturating_add(1),
                            column: (details.column_number.max(0) as u32).saturating_add(1),
                        });
                    }
                }
                let kind = if promise { EntryKind::UnhandledRejection } else { EntryKind::Exception };
                buf.lock().await.push_with("error", message, EntryExtra { kind: Some(kind), stack: frames });
            }
        });
    }
}

/// Script posé sur `Page.addScriptToEvaluateOnNewDocument` (via
/// `evaluate_on_new_document`) pour que les observers tournent dès le tout
/// début du chargement de la page, avant qu'on puisse `evaluate()` quoi que
/// ce soit depuis Rust — condition nécessaire pour capturer LCP (qui se fige
/// dès la première interaction/changement d'onglet) et les layout shifts
/// (qui peuvent survenir dès les premiers ms de rendu).
///
/// Piège trouvé par diagnostic isolé : poser l'observer `layout-shift` avec
/// `buffered: true` AVANT la navigation bloque indéfiniment `Page.goto` sur
/// ce Chrome (le `PerformanceObserver` semble interférer avec le lifecycle
/// `Page.frameNavigated`/`Page.loadEventFired` quand il tente de rejouer un
/// buffer vide au tout premier rendu). `buffered: true` n'apporte de toute
/// façon rien ici : rien n'a encore pu être émis avant l'appel `observe()`
/// puisque le script s'exécute avant tout chargement. Seul l'observer LCP
/// garde `buffered: true`, car il doit pouvoir rattraper une entrée émise
/// entre le moment où Chrome charge le document et celui où ce script
/// s'exécute réellement (l'ordre exact des deux n'est pas garanti par CDP).
const VITALS_SCRIPT: &str = r#"
    window.__spectraVitals = { lcp: 0, cls: 0 };
    try {
        new PerformanceObserver((list) => {
            const entries = list.getEntries();
            const last = entries[entries.length - 1];
            if (last) window.__spectraVitals.lcp = last.startTime;
        }).observe({ type: 'largest-contentful-paint', buffered: true });
    } catch (e) { window.__spectraVitals.lcpError = String(e); }
    try {
        new PerformanceObserver((list) => {
            for (const entry of list.getEntries()) {
                if (!entry.hadRecentInput) window.__spectraVitals.cls += entry.value;
            }
        }).observe({ type: 'layout-shift', buffered: false });
    } catch (e) { window.__spectraVitals.clsError = String(e); }
"#;

async fn install_vitals_observer(page: &Page) {
    page.evaluate_on_new_document(VITALS_SCRIPT).await.ok();
}

/// Une seule tâche, requêtes d'abord : Chrome annonce toujours une requête avant sa réponse, mais des tâches
/// séparées pouvaient traiter la fin avant le début, et la requête restait « en cours » pour toujours.
async fn spawn_network_listeners(page: &Page, buf: SharedNetworkBuffer) {
    let (Ok(mut sent), Ok(mut received), Ok(mut finished), Ok(mut failed), Ok(mut detached)) = (
        page.event_listener::<EventRequestWillBeSent>().await,
        page.event_listener::<EventResponseReceived>().await,
        page.event_listener::<EventLoadingFinished>().await,
        page.event_listener::<EventLoadingFailed>().await,
        page.event_listener::<chromiumoxide::cdp::browser_protocol::page::EventFrameDetached>().await,
    ) else {
        return;
    };
    // la frame principale d'un onglet porte l'identifiant de sa cible
    let main_frame = page.target_id().inner().to_string();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                Some(event) = sent.next() => {
                    let long_lived = matches!(event.r#type, Some(ResourceType::WebSocket) | Some(ResourceType::EventSource));
                    buf.lock().await.record_request(
                        event.request_id.inner().to_string(),
                        event.request.url.clone(),
                        event.request.method.clone(),
                        long_lived,
                        event.request.headers.inner().clone(),
                        event.r#type.as_ref().map(|t| format!("{t:?}")),
                        event.loader_id.inner().to_string(),
                        event.frame_id.as_ref().map(|f| f.inner().to_string()).unwrap_or_default(),
                    );
                }
                Some(event) = received.next() => {
                    let mut b = buf.lock().await;
                    b.record_response(
                        event.request_id.inner(),
                        event.response.status as u16,
                        event.response.status_text.clone(),
                        event.response.headers.inner().clone(),
                        Some(event.response.mime_type.clone()),
                    );
                    let main = event.r#type == ResourceType::Document && event.frame_id.as_ref().is_some_and(|f| f.inner() == &main_frame);
                    if main {
                        b.abandon_others(event.loader_id.inner());
                    }
                }
                Some(event) = finished.next() => buf.lock().await.record_finished(event.request_id.inner()),
                Some(event) = failed.next() => buf.lock().await.record_failure(event.request_id.inner(), event.error_text.clone()),
                Some(event) = detached.next() => buf.lock().await.abandon_frame(event.frame_id.inner()),
                else => break,
            }
        }
    });
}

/// Trames WebSocket du serveur de développement (Vite, webpack) : voir hmr.rs.
async fn spawn_hmr_listener(page: &Page) {
    let target = page.target_id().inner().to_string();
    let buf = crate::hmr::buffer_for(&target);
    if let Ok(mut stream) = page.event_listener::<EventWebSocketFrameReceived>().await {
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let payload = &event.response.payload_data;
                if let Some(ev) = crate::hmr::parse_frame(payload, console::now_ms()) {
                    if let Ok(mut b) = buf.lock() {
                        b.push(ev);
                    }
                } else if crate::hmr::is_hello(payload) {
                    if let Ok(mut b) = buf.lock() {
                        b.mark_socket();
                    }
                }
            }
        });
    }
}

/// Dialogues JavaScript : jamais acceptés d'office (voir dialogs.rs).
/// - `alert` : fermé aussitôt (un seul bouton, sans effet), journalisé ;
/// - `confirm` / `prompt` / `beforeunload` : laissés EN ATTENTE, remontés à l'agent (`browser_dialog`),
///   refusés (dismiss) après `SPECTRA_DIALOG_TIMEOUT_S` s sans réponse.
async fn spawn_dialog_listener(page: &Page, project_key: String) {
    let target = page.target_id().inner().to_string();
    if let Ok(mut stream) = page.event_listener::<EventJavascriptDialogOpening>().await {
        let page = page.clone();
        let target = target.clone();
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let kind = format!("{:?}", event.r#type).to_lowercase();
                let message = event.message.clone();
                let ledger = crate::ledger::ledger_for(&project_key).await;
                if kind == "alert" {
                    let _ = page.execute(HandleJavaScriptDialogParams::builder().accept(true).build().unwrap()).await;
                    crate::dialogs::record(&target, &kind, &message, "accepted_auto");
                    ledger.lock().await.record_dialog(kind, message, "accepted_auto");
                    continue;
                }
                let ts = console::now_ms();
                crate::dialogs::set_pending(
                    &target,
                    crate::dialogs::PendingDialog { kind: kind.clone(), message: message.clone(), default_prompt: event.default_prompt.clone(), url: event.url.clone(), ts },
                );
                ledger.lock().await.record_dialog(kind.clone(), message.clone(), "pending");
                // refus automatique si personne ne répond
                let (page2, target2, project2) = (page.clone(), target.clone(), project_key.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(crate::dialogs::timeout_s())).await;
                    if crate::dialogs::pending(&target2).is_some_and(|d| d.ts == ts) {
                        let _ = page2.execute(HandleJavaScriptDialogParams::builder().accept(false).build().unwrap()).await;
                        crate::dialogs::record(&target2, &kind, &message, "dismissed_timeout");
                        crate::ledger::ledger_for(&project2).await.lock().await.record_dialog(kind, message, "dismissed_timeout");
                    }
                });
            }
        });
    }
    // Fermeture décidée ailleurs (l'utilisateur, la page, une navigation) : on libère la page.
    if let Ok(mut stream) = page.event_listener::<EventJavascriptDialogClosed>().await {
        tokio::spawn(async move {
            while let Some(_event) = stream.next().await {
                if let Some(d) = crate::dialogs::pending(&target) {
                    crate::dialogs::record(&target, &d.kind, &d.message, "closed_by_page");
                }
            }
        });
    }
}

// ─────────────────────────── garde réseau côté Chrome ───────────────────────────

#[derive(Debug, Clone, serde::Serialize)]
pub struct BlockedRequest {
    pub url: String,
    pub reason: String,
    pub ts: u64,
}

fn blocked_registry() -> &'static std::sync::Mutex<HashMap<String, Vec<BlockedRequest>>> {
    static R: OnceLock<std::sync::Mutex<HashMap<String, Vec<BlockedRequest>>>> = OnceLock::new();
    R.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Requêtes refusées par le garde sur cette page depuis `since_ts` (ms).
pub fn blocked_since(target: &str, since_ts: u64) -> Vec<BlockedRequest> {
    blocked_registry().lock().ok().and_then(|m| m.get(target).map(|v| v.iter().filter(|b| b.ts >= since_ts).cloned().collect())).unwrap_or_default()
}

pub(crate) fn record_blocked(target: &str, url: &str, reason: &str) {
    if let Ok(mut m) = blocked_registry().lock() {
        // une page hostile peut multiplier les cadres refusés : mémoire bornée
        if m.len() >= 500 && !m.contains_key(target) {
            m.clear();
        }
        let v = m.entry(target.to_string()).or_default();
        if v.len() >= 30 {
            v.remove(0);
        }
        v.push(BlockedRequest { url: url.chars().take(300).collect(), reason: reason.to_string(), ts: console::now_ms() });
    }
}

/// Schémas de contenu local (jamais le réseau) laissés passer par le garde pour les sous-ressources.
pub(crate) fn is_local_content(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    u.starts_with("data:") || u.starts_with("blob:") || u.starts_with("about:") || u.starts_with("filesystem:")
}

/// En-têtes signés d'une navigation, si le propriétaire a configuré une identité. Document principal
/// seulement : une iframe (publicité, mesure d'audience) n'a pas à savoir quel agent visite la page. Chaque
/// saut de redirection repasse ici et reçoit une signature liée à SON hôte.
fn signed_headers(event: &EventRequestPaused, target: &str) -> Option<Vec<HeaderEntry>> {
    let id = crate::identity::global()?;
    if event.resource_type != ResourceType::Document || event.frame_id.inner() != target {
        return None;
    }
    let added = id.request_headers(&event.request.url)?;
    let is_ours = |k: &str| added.iter().any(|(n, _)| n.eq_ignore_ascii_case(k));
    // `headers` REMPLACE ceux de la requête : on repart donc de tous les en-têtes de Chrome.
    let mut out: Vec<HeaderEntry> = event
        .request
        .headers
        .inner()
        .as_object()?
        .iter()
        .filter(|(k, _)| !is_ours(k))
        .filter_map(|(k, v)| v.as_str().map(|v| HeaderEntry::new(k.clone(), v)))
        .collect();
    out.extend(added.iter().map(|(k, v)| HeaderEntry::new(*k, v.clone())));
    Some(out)
}

/// Intercepte côté Chrome (`Fetch.requestPaused`) les requêtes de document — navigations, redirections à
/// CHAQUE saut, iframes — (mode `documents`, défaut) ou toutes les requêtes (mode `all`) et refuse celles
/// que la politique réseau interdit. Sans cela, Chrome contournerait tout contrôle fait avant `goto`.
async fn spawn_net_guard(page: &Page) {
    use crate::netpolicy::{global, guard_mode, GuardMode};
    let mode = guard_mode();
    let policy = global();
    let enforce = mode != GuardMode::Off && !policy.is_off();
    // La même interception sert à signer les navigations (identity.rs) : active même si le garde est coupé.
    if !enforce && crate::identity::global().is_none() {
        return;
    }
    let pattern = RequestPattern {
        url_pattern: Some("*".to_string()),
        resource_type: if mode == GuardMode::All { None } else { Some(ResourceType::Document) },
        request_stage: None,
    };
    if page.execute(FetchEnableParams { patterns: Some(vec![pattern]), handle_auth_requests: None }).await.is_err() {
        return;
    }
    let target = page.target_id().inner().to_string();
    if let Ok(mut stream) = page.event_listener::<EventRequestPaused>().await {
        let page = page.clone();
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let (page, target) = (page.clone(), target.clone());
                // une tâche par requête : une résolution DNS lente ne doit pas figer les autres
                tokio::spawn(async move {
                    let url = event.request.url.clone();
                    let verdict = if !enforce || is_local_content(&url) { Ok(()) } else { global().check(&url).await };
                    match verdict {
                        Ok(()) => {
                            let mut go = ContinueRequestParams::new(event.request_id.clone());
                            go.headers = signed_headers(&event, &target);
                            let _ = page.execute(go).await;
                        }
                        Err(reason) => {
                            record_blocked(&target, &url, &reason);
                            let _ = page.execute(FailRequestParams::new(event.request_id.clone(), ErrorReason::AccessDenied)).await;
                        }
                    }
                });
            }
        });
    }
}
