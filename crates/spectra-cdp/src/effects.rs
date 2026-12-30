//! Effets d'une action : attendre ce qu'elle a déclenché, et rapporter ce qui a échoué.
//!
//! Avant, une action rendait la main dès que le texte ne bougeait plus pendant ~120 ms. Un clic qui lance
//! une requête renvoyait donc « chargement… », et son vrai résultat apparaissait dans le diff de l'action
//! SUIVANTE : l'agent attribuait un effet à la mauvaise cause. Et un clic qui se soldait par une erreur 500
//! ou une exception ne disait rien.
//!
//! Ici on pose un repère avant d'agir, puis on suit les requêtes parties depuis ce repère. L'attente est
//! plafonnée (`SPECTRA_ACTION_WAIT_MS`, 4 000 ms par défaut) ; une adresse qui atteint le plafond (long
//! polling, flux) n'est plus attendue ensuite sur cet onglet, mais reste signalée.

use crate::console::{self, EntryKind};
use crate::network::RequestRecord;
use chromiumoxide::cdp::browser_protocol::network::{GetResponseBodyParams, RequestId};
use chromiumoxide::page::Page;
use std::time::Duration;
use tokio::time::Instant;

const STEP: Duration = Duration::from_millis(60);
/// Durée maximale d'attente d'un DOM calme quand plus aucune requête n'est en vol.
const QUIET_MAX: Duration = Duration::from_millis(700);
const MAX_LINES: usize = 3;
const MAX_TEXT: usize = 160;

/// Repère posé juste avant une action.
#[derive(Debug, Clone)]
pub struct Mark {
    net: u64,
    ts: u64,
}

/// Ce que l'action a provoqué, en dehors du DOM.
#[derive(Debug, Clone, Default)]
pub struct Effects {
    /// Requêtes en échec et exceptions.
    pub failures: Vec<String>,
    /// Requêtes parties depuis l'action et toujours sans réponse.
    pub pending: Vec<String>,
}

impl Effects {
    /// Lignes à ajouter à la réponse (vide si tout va bien).
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (sign, list) in [("⚠", &self.failures), ("⏳ toujours en cours :", &self.pending)] {
            for l in list.iter().take(MAX_LINES) {
                out.push_str(&format!("\n{sign} {l}"));
            }
            if list.len() > MAX_LINES {
                out.push_str(&format!("\n{sign} … (+{})", list.len() - MAX_LINES));
            }
        }
        out
    }
}

fn max_wait() -> Duration {
    let ms = std::env::var("SPECTRA_ACTION_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4000u64);
    Duration::from_millis(ms.min(30_000))
}

pub async fn mark(page: &Page) -> Mark {
    let net = match crate::observers::network_buffer_for(page).await {
        Some(b) => b.lock().await.mark(),
        None => 0,
    };
    Mark { net, ts: console::now_ms() }
}

async fn signature(page: &Page) -> Option<String> {
    let js = "document.readyState+'|'+(document.body?document.body.innerText.length:0)+'|'+document.getElementsByTagName('*').length";
    tokio::time::timeout(Duration::from_millis(1500), page.evaluate(js)).await.ok()?.ok()?.into_value().ok()
}

/// Attend la fin de ce que l'action a déclenché : requêtes parties depuis le repère, puis DOM calme.
pub async fn settle(page: &Page, mark: &Mark) {
    let Some(buf) = crate::observers::network_buffer_for(page).await else {
        return crate::actions::settle(page, 700).await;
    };
    let cap = Instant::now() + max_wait();
    let mut quiet_since = Instant::now();
    let mut last: Option<String> = None;
    let mut stable = 0;
    loop {
        let sig = signature(page).await;
        // lu APRÈS l'aller-retour ci-dessus : l'annonce de la requête a eu le temps d'arriver
        let waiting = buf.lock().await.awaited_since(mark.net);
        let now = Instant::now();
        if waiting > 0 {
            if now >= cap {
                buf.lock().await.learn_slow(mark.net);
                return;
            }
            quiet_since = now;
            stable = 0;
            last = sig;
        } else {
            let done = sig.as_deref().is_some_and(|s| s.starts_with("complete"));
            if done && sig == last {
                stable += 1;
            } else {
                stable = 0;
                last = sig;
            }
            if stable >= 2 || now.duration_since(quiet_since) >= QUIET_MAX {
                return;
            }
        }
        tokio::time::sleep(STEP).await;
    }
}

/// Laisse une chance à un effet différé (minuterie, animation) : rend la main au premier changement visible,
/// au plus tard après `max_ms`.
pub async fn wait_change(page: &Page, max_ms: u64) {
    let end = Instant::now() + Duration::from_millis(max_ms);
    let first = signature(page).await;
    while Instant::now() < end {
        tokio::time::sleep(STEP).await;
        if signature(page).await != first {
            return;
        }
    }
}

/// Requêtes parties depuis le repère et toujours sans réponse complète.
pub async fn collect_pending(page: &Page, mark: &Mark) -> Vec<String> {
    match crate::observers::network_buffer_for(page).await {
        Some(b) => b.lock().await.causal_pending_since(mark.net).iter().map(short).collect(),
        None => Vec::new(),
    }
}

/// Échecs et requêtes en attente depuis le repère.
pub async fn collect(page: &Page, mark: &Mark) -> Effects {
    let mut fx = Effects::default();
    if let Some(buf) = crate::observers::network_buffer_for(page).await {
        let (failed, pending) = {
            let b = buf.lock().await;
            (b.causal_failures_since(mark.net), b.causal_pending_since(mark.net))
        };
        for (i, r) in failed.iter().enumerate() {
            let body = if i < MAX_LINES { error_body(page, r).await } else { None };
            fx.failures.push(describe_failure(r, body));
        }
        fx.pending = pending.iter().map(short).collect();
    }
    if let Some(buf) = crate::observers::console_buffer_for(page).await {
        for e in buf.lock().await.messages(None, Some(mark.ts)) {
            if e.kind != EntryKind::Console {
                let at = e.location.as_deref().map(|l| format!(" ({})", file_of(l))).unwrap_or_default();
                fx.failures.push(format!("exception : {}{at}", squeeze(&e.text)));
            }
        }
    }
    fx
}

/// Corps d'une réponse d'erreur d'API : c'est là que se trouve la raison (« email déjà pris »).
async fn error_body(page: &Page, r: &RequestRecord) -> Option<String> {
    r.status.filter(|s| *s >= 400)?;
    let textual = r.mime.as_deref().is_some_and(|m| m.contains("json") || m == "text/plain");
    if !textual {
        return None;
    }
    let ask = page.execute(GetResponseBodyParams::new(RequestId::new(r.request_id.clone())));
    let got = tokio::time::timeout(Duration::from_millis(500), ask).await.ok()?.ok()?;
    let text = squeeze(&got.result.body);
    (!got.result.base64_encoded && !text.is_empty()).then_some(text)
}

fn describe_failure(r: &RequestRecord, body: Option<String>) -> String {
    let what = match (&r.failed_reason, r.status) {
        (_, Some(s)) if s >= 400 => s.to_string(),
        (Some(f), _) => f.clone(),
        _ => "échec".to_string(),
    };
    let body = body.map(|b| format!(" : {b}")).unwrap_or_default();
    format!("{} → {what}{body}", short(r))
}

/// `POST /api/save` : sans les paramètres d'adresse, qui portent parfois des jetons d'accès.
fn short(r: &RequestRecord) -> String {
    format!("{} {}", r.method, squeeze(&path_of(&r.url)))
}

pub(crate) fn path_of(url: &str) -> String {
    let bare = url.split(['?', '#']).next().unwrap_or(url);
    match bare.split_once("://") {
        Some((_, rest)) => rest.find('/').map(|i| rest[i..].to_string()).unwrap_or_else(|| "/".into()),
        None => bare.to_string(),
    }
}

/// `https://site/assets/app.js:12:5` → `app.js:12:5`.
fn file_of(location: &str) -> String {
    let tail = location.rsplit('/').next().unwrap_or(location);
    match (tail.find('?'), tail.find(':')) {
        (Some(q), _) => format!("{}{}", &tail[..q], tail[q..].find(':').map(|i| &tail[q + i..]).unwrap_or("")),
        _ => tail.to_string(),
    }
}

fn squeeze(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= MAX_TEXT {
        return one;
    }
    one.chars().take(MAX_TEXT).chain(['…']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adresse_sans_parametres_ni_jeton() {
        assert_eq!(path_of("https://a.fr/api/save?token=secret#x"), "/api/save");
        assert_eq!(path_of("https://a.fr?token=secret"), "/");
        assert_eq!(file_of("https://a.fr/js/app.js?v=2:12:5"), "app.js:12:5");
        assert_eq!(file_of("https://a.fr/js/app.js:12:5"), "app.js:12:5");
    }

    #[test]
    fn texte_borne() {
        let fx = Effects { failures: (0..5).map(|i| format!("f{i}")).collect(), pending: vec![] };
        let t = fx.to_text();
        assert!(t.contains("f2") && !t.contains("f3") && t.contains("(+2)"), "{t}");
        assert_eq!(squeeze(&"é ".repeat(400)).chars().count(), MAX_TEXT + 1);
        assert_eq!(Effects::default().to_text(), "");
    }
}
