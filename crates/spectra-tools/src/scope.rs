//! Périmètre d'un appel d'outil : la session Chrome du projet + (éventuellement) l'agent qui appelle.
//!
//! Sans `session`, l'appel relève de la session principale (comportement historique : un onglet actif,
//! adoption des onglets de l'utilisateur). Avec `session=<id>`, l'agent ne voit et n'agit que sur SES
//! onglets, dans un Chrome qu'il partage avec d'autres agents : il n'utilise jamais « le dernier onglet
//! sélectionné » d'un autre.

use anyhow::Result;
use spectra_cdp::session::TabInfo;
use spectra_cdp::BrowserSession;
use std::ops::Deref;
use std::sync::Arc;

#[derive(Clone)]
pub struct Scoped {
    pub session: Arc<BrowserSession>,
    pub agent: Option<String>,
}

impl Deref for Scoped {
    type Target = BrowserSession;
    fn deref(&self) -> &BrowserSession {
        &self.session
    }
}

impl Scoped {
    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    pub async fn with_page<F, Fut, T>(&self, page_id: Option<&str>, f: F) -> Result<T>
    where
        F: FnOnce(chromiumoxide::page::Page) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        self.session.with_page_as(self.agent(), page_id, f).await
    }

    /// Lignes annonçant les onglets que l'action vient d'ouvrir (vide sinon).
    pub async fn popup_lines(&self, opener: &str) -> String {
        let tabs = self.session.take_popups(self.agent(), opener).await;
        tabs.iter().map(|(id, url)| format!("\n↗ nouvel onglet {id} {url} — browser_tabs action=select page_id={id}")).collect()
    }

    pub async fn describe_pages(&self) -> Vec<TabInfo> {
        self.session.describe_pages_for(self.agent()).await
    }

    pub async fn new_page_ex(&self, url: &str, isolated: bool, background: bool) -> Result<String> {
        self.session.new_page_in(self.agent(), url, isolated, background, !background).await
    }

    pub async fn select_page(&self, id: &str) -> Result<()> {
        self.session.select_page_for(self.agent(), id).await
    }

    pub async fn clean_tabs(&self) -> usize {
        self.session.clean_tabs_for(self.agent()).await
    }

    pub async fn active_page(&self) -> Option<String> {
        match self.agent() {
            Some(_) => self.describe_pages().await.into_iter().find(|t| t.active).map(|t| t.id),
            None => self.session.active_page().await,
        }
    }

    /// Ferme un onglet DU PÉRIMÈTRE : jamais celui d'un autre agent, ni (pour un agent) de la session principale.
    pub async fn close_page(&self, id: &str) -> Result<()> {
        let owner = self.session.owner_of(id).await;
        if owner.as_deref() != self.agent() {
            anyhow::bail!("l'onglet {id} n'est pas à cette session : fermeture refusée");
        }
        self.session.close_page(id).await
    }
}

/// Ce que le serveur retient d'une session d'agent (le Chrome et les onglets sont dans `BrowserSession`).
#[derive(Debug, Clone)]
pub struct AgentInfo {
    pub project: String,
    pub owner_pid: Option<u32>,
    pub created_ms: u64,
}

/// Identifiant de session accepté : 1 à 64 caractères parmi lettres, chiffres, `-`, `_`, `.`, `:`.
pub fn validate_session_id(id: &str) -> Result<&str> {
    if id.is_empty() || id.chars().count() > 64 {
        anyhow::bail!("session : 1 à 64 caractères");
    }
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')) {
        anyhow::bail!("session « {id} » refusée : lettres, chiffres, - _ . : seulement");
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiants() {
        assert!(validate_session_id("agent-1").is_ok());
        assert!(validate_session_id("a.b:c_d").is_ok());
        for bad in ["", "a b", "../x", "a/b", "é", &"x".repeat(65)] {
            assert!(validate_session_id(bad).is_err(), "{bad}");
        }
    }
}
