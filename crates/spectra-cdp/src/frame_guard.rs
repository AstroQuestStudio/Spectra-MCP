//! Garde réseau du navigateur entier.
//!
//! Le garde de `observers.rs` est posé sur chaque onglet. Chrome fait tourner l'iframe d'un autre site dans son
//! propre processus, hors de cet onglet : ses redirections et les cadres qu'elle ouvre lui échappaient, et une
//! page hostile pouvait envoyer une requête au réseau interne. Celui-ci s'attache au navigateur, donc voit les
//! navigations de tous les cadres.
//!
//! Il a sa propre connexion : une réponse qui attendrait celle du pilotage pourrait se bloquer avec elle.

use crate::netpolicy::{global, guard_mode, GuardMode};
use crate::observers::{is_local_content, record_blocked};
use anyhow::{Context, Result};
use chromiumoxide::cdp::browser_protocol::fetch::{ContinueRequestParams, EnableParams, EventRequestPaused, FailRequestParams, RequestPattern};
use chromiumoxide::cdp::browser_protocol::network::{ErrorReason, ResourceType};
use chromiumoxide::cdp::{CdpEvent, CdpEventMessage};
use chromiumoxide::conn::Connection;
use chromiumoxide::types::{Command, Message};
use futures::stream::{FuturesUnordered, StreamExt};
use std::time::Duration;

/// Garde actif tant que cette valeur existe.
pub struct Guard(tokio::task::JoinHandle<()>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Installe le garde (aucun si le propriétaire l'a coupé). Une erreur ici doit empêcher la session : sans lui, la
/// politique réseau n'est pas tenue.
pub async fn install(ws_url: &str) -> Result<Option<Guard>> {
    let mode = guard_mode();
    if mode == GuardMode::Off || global().is_off() {
        return Ok(None);
    }
    let started = async {
        let mut conn = Connection::<CdpEventMessage>::connect(ws_url).await?;
        let pattern = RequestPattern {
            url_pattern: Some("*".to_string()),
            resource_type: if mode == GuardMode::All { None } else { Some(ResourceType::Document) },
            request_stage: None,
        };
        let id = send(&mut conn, EnableParams { patterns: Some(vec![pattern]), handle_auth_requests: None })?;
        while let Some(msg) = conn.next().await {
            if let Message::Response(r) = msg? {
                if r.id == id {
                    if let Some(e) = r.error {
                        anyhow::bail!("{e}");
                    }
                    return Ok(conn);
                }
            }
        }
        anyhow::bail!("connexion fermée")
    };
    let conn = tokio::time::timeout(Duration::from_secs(5), started)
        .await
        .map_err(|_| anyhow::anyhow!("délai dépassé"))
        .and_then(|r| r)
        .context("garde réseau du navigateur impossible à installer")?;
    Ok(Some(Guard(tokio::spawn(run(conn)))))
}

fn send<C: Command>(conn: &mut Connection<CdpEventMessage>, cmd: C) -> Result<chromiumoxide::types::CallId> {
    Ok(conn.submit_command(cmd.identifier(), None, serde_json::to_value(&cmd)?)?)
}

async fn run(mut conn: Connection<CdpEventMessage>) {
    let mut checks = FuturesUnordered::new();
    loop {
        tokio::select! {
            msg = conn.next() => match msg {
                Some(Ok(Message::Event(CdpEventMessage { params: CdpEvent::FetchRequestPaused(e), .. }))) => checks.push(verdict(e)),
                // un message que cette version ne sait pas lire n'arrête pas le garde
                Some(Ok(_)) | Some(Err(chromiumoxide::error::CdpError::Serde(_))) => {}
                _ => break,
            },
            Some((event, refused)) = checks.next(), if !checks.is_empty() => {
                let id = event.request_id.clone();
                let sent = match refused {
                    None => send(&mut conn, ContinueRequestParams::new(id)),
                    Some(why) => {
                        record_blocked(event.frame_id.inner(), &event.request.url, &why);
                        send(&mut conn, FailRequestParams::new(id, ErrorReason::AccessDenied))
                    }
                };
                if sent.is_err() {
                    break;
                }
            }
        }
    }
    tracing::debug!("garde réseau du navigateur : connexion fermée");
}

async fn verdict(event: Box<EventRequestPaused>) -> (Box<EventRequestPaused>, Option<String>) {
    let url = event.request.url.clone();
    let refused = if is_local_content(&url) { None } else { global().check(&url).await.err() };
    (event, refused)
}
