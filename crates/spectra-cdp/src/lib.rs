pub mod actions;
pub mod audit;
pub mod console;
pub mod design;
pub mod dialogs;
pub mod effects;
pub mod hmr;
pub mod identity;
pub mod launcher;
pub mod lens;
pub mod ledger;
pub mod names;
pub mod netpolicy;
pub mod network;
pub mod observers;
pub mod params_types;
pub mod process;
pub mod raw_ax;
pub mod refs;
pub mod render;
pub mod session;
pub mod snapshot;
pub mod source;
pub mod visual;
pub mod walls;

use anyhow::{bail, Result};
use chromiumoxide::page::Page;

pub use launcher::{launch_or_attach, launch_or_attach_ex, LaunchMode, LaunchOutcome};
pub use session::BrowserSession;
pub use snapshot::{Snapshot, SnapshotNode};

/// Champs où l'on peut écrire, et listes : restreignent la recherche par libellé.
pub const TEXT_ROLES: &[&str] = &["textbox", "searchbox", "combobox", "spinbutton"];
pub const SELECT_ROLES: &[&str] = &["combobox", "listbox"];

/// Cible d'une action : une ref (`e12`) ou le libellé EXACT d'un élément (`Valider`, `Ligne 3 > Supprimer`).
/// Jamais d'à-peu-près : un libellé absent ou porté par plusieurs éléments est une erreur qui liste les
/// candidats avec leurs refs. `roles` vide = tout élément actionnable.
pub async fn resolve_target(page: &Page, key: &str, roles: &[&str]) -> Result<i64> {
    if actions::is_ref(key) {
        return resolve_known_ref(page, key).await;
    }
    let nodes = snapshot::fetch_nodes(page).await?;
    let found = lens::exact(&nodes, key, roles);
    if let [one] = found.as_slice() {
        return Ok(one.backend);
    }
    let target = page.target_id().inner().to_string();
    let mut refs = refs::take(&target).await;
    let near: Vec<String> = if found.is_empty() {
        lens::find(&nodes, &mut refs, key, 4, None, &[]).into_iter().map(|h| h.text).collect()
    } else {
        found.iter().take(6).map(|h| format!("[{} {} {}]  ‹{}›", refs.ref_for(h.backend), h.role, h.name, h.ctx)).collect()
    };
    refs::put(&target, refs).await;
    if found.is_empty() {
        bail!("introuvable: « {key} »{}", if near.is_empty() { String::new() } else { format!(" — proches :\n{}", near.join("\n")) });
    }
    bail!("ambigu: {} éléments « {key} » — vise une ref, ou écris « contexte > {key} » :\n{}", found.len(), near.join("\n"))
}

pub async fn resolve_ref(page: &Page, r: &str) -> Result<i64> {
    resolve_target(page, r, &[]).await
}

/// Résout une ref de snapshot (`"e12"`) en backend_node_id CDP pour la page
/// donnée. Erreur explicite `stale_ref` si la ref n'existe pas dans le
/// dernier snapshot pris sur cette page (fail-fast plutôt qu'un fallback
/// silencieux sur un mauvais élément — voir refs.rs).
async fn resolve_known_ref(page: &Page, r: &str) -> Result<i64> {
    let target = page.target_id().inner().to_string();
    match refs::resolve(&target, r).await {
        Some(id) => Ok(id),
        None => bail!("stale_ref: la référence '{r}' n'existe pas dans le dernier snapshot de cette page — reprends un browser_snapshot"),
    }
}
