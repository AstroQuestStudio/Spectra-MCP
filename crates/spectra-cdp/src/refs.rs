//! Refs STABLES d'éléments (`e12`), propres à chaque page.
//!
//! Avant : les refs étaient un index de parcours recalculé à chaque capture,
//! donc chaque action les renumérotait et l'agent devait relire un snapshot
//! avant tout nouveau clic (coût en jetons + erreurs `stale_ref`).
//!
//! Maintenant : une ref est attribuée UNE fois à un élément (clé = son
//! `backendDOMNodeId`, stable tant que le nœud DOM vit) et ne change plus
//! tant que l'élément existe. Une ref d'un snapshot précédent reste donc
//! valide après une action, un diff ou un `find`. Les numéros ne sont jamais
//! réutilisés dans un même document (compteur monotone) ; une navigation vers
//! un nouveau document remet le compteur à zéro.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use tokio::sync::Mutex as AsyncMutex;

#[derive(Debug, Clone, Default)]
pub struct PageRefs {
    by_backend: HashMap<i64, u32>,
    by_ref: HashMap<u32, i64>,
    next: u32,
}

impl PageRefs {
    /// Ref de l'élément, créée à la demande.
    pub fn ref_for(&mut self, backend_id: i64) -> String {
        if let Some(n) = self.by_backend.get(&backend_id) {
            return format!("e{n}");
        }
        self.next += 1;
        self.by_backend.insert(backend_id, self.next);
        self.by_ref.insert(self.next, backend_id);
        format!("e{}", self.next)
    }

    pub fn backend_of(&self, r: &str) -> Option<i64> {
        let n: u32 = r.trim().trim_start_matches('[').trim_end_matches(']').strip_prefix('e')?.parse().ok()?;
        self.by_ref.get(&n).copied()
    }

    /// Après une capture complète : oublie les éléments disparus (les numéros
    /// restent réservés). Si AUCUN élément connu n'existe encore, c'est un
    /// nouveau document : on repart de zéro.
    pub fn reconcile(&mut self, alive: &HashSet<i64>) {
        if self.by_backend.is_empty() {
            return;
        }
        if !self.by_backend.keys().any(|b| alive.contains(b)) {
            *self = PageRefs::default();
            return;
        }
        self.by_backend.retain(|b, _| alive.contains(b));
        self.by_ref.retain(|_, b| alive.contains(b));
    }

    pub fn len(&self) -> usize {
        self.by_ref.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_ref.is_empty()
    }
}

static REGISTRY: OnceLock<AsyncMutex<HashMap<String, PageRefs>>> = OnceLock::new();

fn registry() -> &'static AsyncMutex<HashMap<String, PageRefs>> {
    REGISTRY.get_or_init(|| AsyncMutex::new(HashMap::new()))
}

/// Copie de travail des refs de la page (rendue ensuite par `put`).
pub async fn take(page_target_id: &str) -> PageRefs {
    registry().lock().await.get(page_target_id).cloned().unwrap_or_default()
}

pub async fn put(page_target_id: &str, refs: PageRefs) {
    registry().lock().await.insert(page_target_id.to_string(), refs);
}

/// Oublie toutes les refs de la page (navigation vers un nouveau document).
pub async fn reset(page_target_id: &str) {
    registry().lock().await.remove(page_target_id);
}

pub async fn tracked_pages() -> usize {
    registry().lock().await.len()
}

pub async fn resolve(page_target_id: &str, r: &str) -> Option<i64> {
    registry().lock().await.get(page_target_id).and_then(|m| m.backend_of(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_stables_et_jamais_reutilisees() {
        let mut p = PageRefs::default();
        assert_eq!(p.ref_for(100), "e1");
        assert_eq!(p.ref_for(200), "e2");
        assert_eq!(p.ref_for(100), "e1");
        let alive: HashSet<i64> = [200, 300].into_iter().collect();
        p.reconcile(&alive);
        assert_eq!(p.backend_of("e1"), None);
        assert_eq!(p.backend_of("e2"), Some(200));
        // le numéro 1 n'est pas réattribué
        assert_eq!(p.ref_for(300), "e3");
    }

    #[test]
    fn nouveau_document_remet_a_zero() {
        let mut p = PageRefs::default();
        p.ref_for(1);
        p.ref_for(2);
        let alive: HashSet<i64> = [900, 901].into_iter().collect();
        p.reconcile(&alive);
        assert!(p.is_empty());
        assert_eq!(p.ref_for(900), "e1");
    }

    #[test]
    fn resolution_tolerante() {
        let mut p = PageRefs::default();
        p.ref_for(42);
        assert_eq!(p.backend_of("[e1]"), Some(42));
        assert_eq!(p.backend_of("e1"), Some(42));
        assert_eq!(p.backend_of("x1"), None);
    }
}
