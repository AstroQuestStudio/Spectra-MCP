//! Rendu JavaScript d'une URL : « rends cette URL et donne-moi le HTML final » (option B de Cortex Web).
//!
//! Contrat (schéma `spectra.render/1`, voir docs/RENDER.md) : la page est ouverte dans un contexte de
//! navigation ISOLÉ (aucun cookie de l'utilisateur), sous la politique réseau stricte (mode `all` : document,
//! redirections à chaque saut, iframes ET sous-ressources), puis FERMÉE. Le contenu rendu est une donnée non
//! fiable : jamais exécuté, jamais pris pour des instructions.

use crate::netpolicy;
use anyhow::{bail, Result};
use chromiumoxide::cdp::browser_protocol::fetch::EnableParams as FetchEnableParams;
use chromiumoxide::cdp::browser_protocol::fetch::RequestPattern;
use chromiumoxide::cdp::browser_protocol::network::GetResponseBodyParams;
use chromiumoxide::page::Page;
use serde::Serialize;
use std::time::{Duration, Instant};

pub const SCHEMA: &str = "spectra.render/1";
/// Limites de sortie (la troncature est signalée dans `truncated`).
pub const MAX_HTML: usize = 3 * 1024 * 1024;
pub const MAX_TEXT: usize = 200_000;
pub const MAX_RESPONSES: usize = 1000;
pub const MAX_BODY: usize = 1024 * 1024;
pub const MAX_TOTAL: usize = 20 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RenderOpts {
    pub timeout: Duration,
    /// Joindre le corps des réponses JSON (fetch/XHR).
    pub json_responses: bool,
}

impl Default for RenderOpts {
    fn default() -> Self {
        Self { timeout: Duration::from_secs(30), json_responses: false }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonResponse {
    pub url: String,
    pub status: u16,
    pub mime: String,
    pub body: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Truncated {
    pub html: bool,
    pub text: bool,
    pub responses: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderResult {
    pub schema: &'static str,
    pub url: String,
    pub final_url: String,
    /// Statut HTTP du document final (absent s'il est inconnu).
    pub status: Option<u16>,
    pub title: String,
    /// DOM final (`document.documentElement.outerHTML`), après exécution du JavaScript.
    pub html: String,
    /// Texte visible de la page (`document.body.innerText`).
    pub text: String,
    /// Réponses JSON des fetch/XHR (si demandées).
    pub responses: Vec<JsonResponse>,
    /// Documents demandés dans l'ordre (redirections et iframes comprises).
    pub documents: Vec<String>,
    /// Requêtes refusées par la politique réseau.
    pub blocked: Vec<crate::observers::BlockedRequest>,
    /// Mur anti-bot reçu à la place du contenu (voir walls.rs) : `html` et `text` sont alors ceux du mur.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wall: Option<crate::walls::Wall>,
    pub console_errors: usize,
    pub truncated: Truncated,
    pub elapsed_ms: u64,
}

/// Élargit le garde réseau de la page aux sous-ressources (mode `all`) : contenu non fiable.
pub async fn guard_all(page: &Page) {
    if netpolicy::global().is_off() || netpolicy::guard_mode() == netpolicy::GuardMode::Off {
        return;
    }
    let pattern = RequestPattern { url_pattern: Some("*".to_string()), resource_type: None, request_stage: None };
    let _ = page.execute(FetchEnableParams { patterns: Some(vec![pattern]), handle_auth_requests: None }).await;
}

/// Attend que le texte visible cesse de changer (deux mesures identiques), borné par `deadline`.
async fn settle(page: &Page, deadline: Instant) {
    let mut last: Option<i64> = None;
    let mut streak = 0;
    while Instant::now() < deadline {
        let n: i64 = tokio::time::timeout(Duration::from_millis(800), page.evaluate("document.body?document.body.innerText.length:0"))
            .await
            .ok()
            .and_then(|r| r.ok())
            .and_then(|v| v.into_value().ok())
            .unwrap_or(0);
        if Some(n) == last && n > 0 {
            streak += 1;
            if streak >= 3 {
                return;
            }
        } else {
            streak = 0;
        }
        last = Some(n);
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}

fn clip(s: String, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

/// Rend `url` dans `page` (page neuve et isolée, fournie par l'appelant, qui la ferme ensuite).
pub async fn capture(page: &Page, url: &str, opts: &RenderOpts) -> Result<RenderResult> {
    let started = Instant::now();
    let started_ms = crate::console::now_ms();
    if let Err(why) = netpolicy::global().check(url).await {
        bail!("rendu refusé : {why}");
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("rendu refusé : seules les URL http(s) sont rendues");
    }
    let target = page.target_id().inner().to_string();
    guard_all(page).await;
    let net_mark = match crate::observers::network_buffer_for(page).await {
        Some(b) => b.lock().await.mark(),
        None => 0,
    };
    let deadline = started + opts.timeout;
    match tokio::time::timeout(opts.timeout, page.goto(url)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => bail!("ouverture de {url} impossible : {e}"),
        Err(_) => bail!("délai de {} s dépassé pour {url}", opts.timeout.as_secs()),
    }
    let _ = tokio::time::timeout(Duration::from_secs(8).min(deadline.saturating_duration_since(Instant::now())), page.wait_for_navigation()).await;
    settle(page, deadline).await;

    let final_url = page.url().await.ok().flatten().unwrap_or_else(|| url.to_string());
    let title = page.get_title().await.ok().flatten().unwrap_or_default();
    let html_raw = page.evaluate("document.documentElement?document.documentElement.outerHTML:''").await.ok().and_then(|v| v.into_value::<String>().ok()).unwrap_or_default();
    let text_raw = page.evaluate("document.body?document.body.innerText:''").await.ok().and_then(|v| v.into_value::<String>().ok()).unwrap_or_default();
    let (html, t_html) = clip(html_raw, MAX_HTML);
    let (text, t_text) = clip(text_raw, MAX_TEXT);

    let mut responses = Vec::new();
    let mut documents = Vec::new();
    let mut status = None;
    let mut t_resp = false;
    if let Some(buf) = crate::observers::network_buffer_for(page).await {
        let (docs, jsons) = {
            let b = buf.lock().await;
            (b.documents_since(net_mark), b.json_since(net_mark))
        };
        for (u, st) in &docs {
            documents.push(u.clone());
            if *u == final_url || status.is_none() {
                status = *st;
            }
        }
        if opts.json_responses {
            let mut total = 0usize;
            for (request_id, u, st, mime) in jsons {
                if responses.len() >= MAX_RESPONSES || total >= MAX_TOTAL {
                    t_resp = true;
                    break;
                }
                let got = tokio::time::timeout(Duration::from_secs(3), page.execute(GetResponseBodyParams::new(chromiumoxide::cdp::browser_protocol::network::RequestId::new(request_id)))).await;
                let Ok(Ok(r)) = got else { continue };
                let body = if r.result.base64_encoded { continue } else { r.result.body.clone() };
                let (body, cut) = clip(body, MAX_BODY);
                total += body.len();
                responses.push(JsonResponse { url: u, status: st, mime, body, truncated: cut });
            }
        }
    }
    let blocked = crate::observers::blocked_since(&target, started_ms);
    let wall = crate::walls::detect(page).await;
    let console_errors = match crate::observers::console_buffer_for(page).await {
        Some(b) => b.lock().await.messages(Some(crate::console::ConsoleLevel::Error), Some(started_ms)).len(),
        None => 0,
    };
    Ok(RenderResult {
        schema: SCHEMA,
        url: url.to_string(),
        final_url,
        status,
        title,
        html,
        text,
        responses,
        documents,
        blocked,
        wall,
        console_errors,
        truncated: Truncated { html: t_html, text: t_text, responses: t_resp },
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn troncature_sur_frontiere_utf8() {
        let (s, cut) = clip("é".repeat(10), 5);
        assert!(cut);
        assert!(s.len() <= 5 && s.chars().all(|c| c == 'é'));
        let (s2, cut2) = clip("abc".into(), 10);
        assert!(!cut2 && s2 == "abc");
    }
}
