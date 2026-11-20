use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::OnceLock;
use tokio::sync::Mutex as AsyncMutex;

use crate::console::now_ms;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind")]
pub enum LedgerEvent {
    Navigate { url: String, ts: u64 },
    Action { op: String, target: String, ok: bool, ts: u64 },
    Error { message: String, ts: u64 },
    /// Dialogue JS (voir dialogs.rs). `resolution` : accepted_auto (alert seulement) | pending |
    /// accepted | dismissed | dismissed_timeout | closed_by_page. Un confirm/prompt/beforeunload
    /// n'est JAMAIS accepté d'office : il reste `pending` jusqu'à la décision de l'agent.
    Dialog { dialog_type: String, message: String, resolution: String, ts: u64 },
}

/// Journal passif d'une session: chaque tool pousse un évènement en fin de
/// traitement (coût quasi nul), sans jamais changer son propre comportement
/// ou son format de retour. `browser_report` lit ce journal a posteriori pour
/// compiler une vue d'ensemble — l'agent n'a plus besoin de se souvenir de
/// tout l'historique de la conversation pour savoir "qu'est-ce qui s'est
/// passé dans cette session de test".
#[derive(Debug, Default)]
pub struct SessionLedger {
    events: Vec<LedgerEvent>,
}

/// Nombre maximal d'évènements gardés par journal.
pub const MAX_EVENTS: usize = 2000;

pub type SharedLedger = Arc<AsyncMutex<SessionLedger>>;

static REGISTRY: OnceLock<AsyncMutex<HashMap<String, SharedLedger>>> = OnceLock::new();

fn registry() -> &'static AsyncMutex<HashMap<String, SharedLedger>> {
    REGISTRY.get_or_init(|| AsyncMutex::new(HashMap::new()))
}

/// Oublie le journal d'un projet (session fermée).
pub async fn forget(project_key: &str) {
    registry().lock().await.remove(project_key);
}

pub async fn ledger_for(project_key: &str) -> SharedLedger {
    let mut reg = registry().lock().await;
    reg.entry(project_key.to_string())
        .or_insert_with(|| Arc::new(AsyncMutex::new(SessionLedger::default())))
        .clone()
}

impl SessionLedger {
    pub fn record_navigate(&mut self, url: String) {
        self.push(LedgerEvent::Navigate { url, ts: now_ms() });
    }

    pub fn record_action(&mut self, op: impl Into<String>, target: impl Into<String>, ok: bool) {
        self.push(LedgerEvent::Action { op: op.into(), target: target.into(), ok, ts: now_ms() });
    }

    pub fn record_error(&mut self, message: impl Into<String>) {
        self.push(LedgerEvent::Error { message: message.into(), ts: now_ms() });
    }

    pub fn record_dialog(&mut self, dialog_type: impl Into<String>, message: impl Into<String>, resolution: impl Into<String>) {
        self.push(LedgerEvent::Dialog {
            dialog_type: dialog_type.into(),
            message: message.into(),
            resolution: resolution.into(),
            ts: now_ms(),
        });
    }

    /// Plafond du journal : au-delà, les plus anciens évènements sont oubliés (pas de croissance sans fin).
    fn push(&mut self, e: LedgerEvent) {
        if self.events.len() >= MAX_EVENTS {
            self.events.drain(0..MAX_EVENTS / 4);
        }
        self.events.push(e);
    }

    pub fn events(&self) -> &[LedgerEvent] {
        &self.events
    }

    pub fn events_since(&self, since_ts: Option<u64>) -> Vec<&LedgerEvent> {
        self.events
            .iter()
            .filter(|e| {
                let ts = match e {
                    LedgerEvent::Navigate { ts, .. } => *ts,
                    LedgerEvent::Action { ts, .. } => *ts,
                    LedgerEvent::Error { ts, .. } => *ts,
                    LedgerEvent::Dialog { ts, .. } => *ts,
                };
                since_ts.is_none_or(|s| ts >= s)
            })
            .collect()
    }
}
