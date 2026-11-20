//! Dialogues JavaScript (`alert`, `confirm`, `prompt`, `beforeunload`) : jamais acceptés d'office.
//!
//! Règle : un `alert` n'a qu'un bouton « OK » sans effet, il est fermé tout de suite (et journalisé).
//! `confirm`, `prompt` et `beforeunload` sont des QUESTIONS : elles restent en attente et sont remontées à
//! l'agent, qui décide explicitement avec `browser_dialog` (accept | dismiss). Tant qu'une question est en
//! attente, la page est bloquée par Chrome : tout outil qui agirait sur cette page rend aussitôt une erreur
//! qui décrit la question (voir `BrowserSession::with_page`), au lieu de rester accroché. Si personne ne
//! répond dans `SPECTRA_DIALOG_TIMEOUT_S` secondes (défaut 120), la question est REFUSÉE (dismiss : le choix
//! sans effet de bord) et journalisée « dismissed_timeout ».

use chromiumoxide::cdp::browser_protocol::page::HandleJavaScriptDialogParams;
use chromiumoxide::page::Page;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use tokio::sync::watch;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PendingDialog {
    /// alert | confirm | prompt | beforeunload
    pub kind: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_prompt: Option<String>,
    pub url: String,
    pub ts: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DialogRecord {
    pub kind: String,
    pub message: String,
    /// accepted_auto (alert) | accepted | dismissed | dismissed_timeout | closed_by_page
    pub resolution: String,
    pub ts: u64,
}

struct PageDialogs {
    tx: watch::Sender<Option<PendingDialog>>,
    history: VecDeque<DialogRecord>,
}

fn registry() -> &'static Mutex<HashMap<String, PageDialogs>> {
    static R: OnceLock<Mutex<HashMap<String, PageDialogs>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn entry<'a>(m: &'a mut HashMap<String, PageDialogs>, target: &str) -> &'a mut PageDialogs {
    m.entry(target.to_string()).or_insert_with(|| PageDialogs { tx: watch::channel(None).0, history: VecDeque::new() })
}

fn now_ms() -> u64 {
    crate::console::now_ms()
}

/// Délai avant refus automatique d'une question laissée sans réponse (secondes).
pub fn timeout_s() -> u64 {
    std::env::var("SPECTRA_DIALOG_TIMEOUT_S").ok().and_then(|v| v.parse().ok()).filter(|&n: &u64| n >= 5).unwrap_or(120)
}

/// Une question vient de s'ouvrir sur cette page.
pub fn set_pending(target: &str, d: PendingDialog) {
    if let Ok(mut m) = registry().lock() {
        let e = entry(&mut m, target);
        e.tx.send_replace(Some(d));
    }
}

pub fn pending(target: &str) -> Option<PendingDialog> {
    registry().lock().ok().and_then(|m| m.get(target).and_then(|e| e.tx.borrow().clone()))
}

/// Journalise la fin d'un dialogue (et libère la page s'il était en attente).
pub fn record(target: &str, kind: &str, message: &str, resolution: &str) {
    if let Ok(mut m) = registry().lock() {
        let e = entry(&mut m, target);
        if e.history.len() >= 20 {
            e.history.pop_front();
        }
        e.history.push_back(DialogRecord { kind: kind.into(), message: message.chars().take(300).collect(), resolution: resolution.into(), ts: now_ms() });
        e.tx.send_replace(None);
    }
}

pub fn history(target: &str) -> Vec<DialogRecord> {
    registry().lock().ok().and_then(|m| m.get(target).map(|e| e.history.iter().cloned().collect())).unwrap_or_default()
}

/// Oublie tout ce qui concerne une page fermée (pas de fuite mémoire).
pub fn forget(target: &str) {
    if let Ok(mut m) = registry().lock() {
        m.remove(target);
    }
}

pub fn tracked_pages() -> usize {
    registry().lock().map(|m| m.len()).unwrap_or(0)
}

/// Se réveille dès qu'une question est (ou était déjà) en attente sur cette page.
pub async fn wait_pending(target: &str) -> PendingDialog {
    let mut rx = {
        let mut m = registry().lock().expect("registre des dialogues");
        entry(&mut m, target).tx.subscribe()
    };
    loop {
        if let Some(d) = rx.borrow_and_update().clone() {
            return d;
        }
        if rx.changed().await.is_err() {
            // le registre a oublié la page : plus de dialogue possible, on attend indéfiniment (la course est perdue)
            std::future::pending::<()>().await;
        }
    }
}

/// Texte d'erreur rendu à l'agent quand une question bloque la page.
pub fn blocked_message(d: &PendingDialog) -> String {
    let default = d.default_prompt.as_deref().filter(|s| !s.is_empty()).map(|s| format!(", valeur par défaut « {s} »")).unwrap_or_default();
    format!(
        "dialogue JavaScript en attente : {} « {} »{default} (page {}). L'action a peut-être déjà eu lieu. Décide avec browser_dialog action=accept|dismiss (text=… pour un prompt) ; rien n'est accepté automatiquement{}.",
        d.kind,
        d.message.chars().take(200).collect::<String>(),
        d.url,
        format!(" ; refus automatique après {} s", timeout_s())
    )
}

/// Répond à la question en attente sur la page. `accept=false` = Annuler / rester sur la page.
pub async fn resolve(page: &Page, accept: bool, prompt_text: Option<String>) -> anyhow::Result<DialogRecord> {
    let target = page.target_id().inner().to_string();
    let Some(d) = pending(&target) else {
        anyhow::bail!("aucun dialogue en attente sur cette page");
    };
    let mut b = HandleJavaScriptDialogParams::builder().accept(accept);
    if let Some(t) = prompt_text.filter(|_| accept) {
        b = b.prompt_text(t);
    }
    let params = b.build().map_err(|e| anyhow::anyhow!("paramètres de dialogue invalides: {e}"))?;
    page.execute(params).await?;
    let resolution = if accept { "accepted" } else { "dismissed" };
    record(&target, &d.kind, &d.message, resolution);
    Ok(DialogRecord { kind: d.kind, message: d.message, resolution: resolution.into(), ts: now_ms() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pd(kind: &str) -> PendingDialog {
        PendingDialog { kind: kind.into(), message: "Supprimer ?".into(), default_prompt: None, url: "http://x/".into(), ts: 1 }
    }

    #[test]
    fn pending_puis_record_libere() {
        let t = "T-test-1";
        assert!(pending(t).is_none());
        set_pending(t, pd("confirm"));
        assert_eq!(pending(t).unwrap().kind, "confirm");
        record(t, "confirm", "Supprimer ?", "dismissed");
        assert!(pending(t).is_none());
        let h = history(t);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].resolution, "dismissed");
        forget(t);
        assert!(history(t).is_empty());
    }

    #[test]
    fn historique_borne() {
        let t = "T-test-2";
        for i in 0..50 {
            record(t, "alert", &format!("m{i}"), "accepted_auto");
        }
        assert_eq!(history(t).len(), 20);
        assert_eq!(history(t).last().unwrap().message, "m49");
        forget(t);
    }

    #[tokio::test]
    async fn wait_pending_se_reveille() {
        let t = "T-test-3";
        let h = tokio::spawn(async move { wait_pending("T-test-3").await });
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        set_pending(t, pd("beforeunload"));
        let d = tokio::time::timeout(std::time::Duration::from_secs(2), h).await.unwrap().unwrap();
        assert_eq!(d.kind, "beforeunload");
        // déjà en attente : retour immédiat
        let d2 = tokio::time::timeout(std::time::Duration::from_millis(200), wait_pending(t)).await.unwrap();
        assert_eq!(d2.kind, "beforeunload");
        forget(t);
    }

    #[test]
    fn message_dit_quoi_faire() {
        let m = blocked_message(&pd("confirm"));
        assert!(m.contains("browser_dialog") && m.contains("confirm") && m.contains("Supprimer"));
        assert!(m.contains("rien n'est accepté automatiquement"));
    }
}
