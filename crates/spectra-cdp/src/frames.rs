//! Contenu des iframes dans l'arbre d'accessibilité.
//!
//! `Accessibility.getFullAXTree` s'arrête au bord de chaque iframe. On lit donc l'arbre de chaque cadre et on
//! le greffe sous son élément `Iframe` : ses champs et boutons ont alors des refs et des libellés comme les
//! autres, et les identifiants DOM comme les coordonnées restent ceux de la page.
//!
//! Limite : Chrome isole un cadre d'un AUTRE site dans son propre processus, où cette session ne voit rien. Le
//! cadre est alors annoncé comme non lu, jamais passé sous silence. `SPECTRA_FRAMES=all` lève cette isolation
//! au lancement de Chrome (voir docs/SECURITY.md pour ce que cela coûte).

use crate::raw_ax::{parse_nodes, RawAxNode, RawGetFullAxTree};
use chromiumoxide::cdp::browser_protocol::dom::{BackendNodeId, DescribeNodeParams, GetBoxModelParams, GetFrameOwnerParams};
use chromiumoxide::cdp::browser_protocol::page::{FrameTree, GetFrameTreeParams};
use chromiumoxide::page::Page;
use std::time::Duration;

/// Rôle d'un cadre dont le contenu n'est pas lisible ; son nom porte le titre et l'hôte.
pub const FOREIGN: &str = "IframeForeign";
const MAX_FRAMES: usize = 40;
const PER_FRAME: Duration = Duration::from_secs(2);

/// Le propriétaire accepte-t-il de lever l'isolation des sites pour lire tous les cadres ?
pub fn read_all() -> bool {
    std::env::var("SPECTRA_FRAMES").is_ok_and(|v| v.trim().eq_ignore_ascii_case("all"))
}

fn child_ids(tree: &FrameTree, out: &mut Vec<String>) {
    for c in tree.child_frames.iter().flatten() {
        out.push(c.frame.id.inner().to_string());
        child_ids(c, out);
    }
}

/// Ajoute à `nodes` le contenu des cadres de la page.
pub async fn graft(page: &Page, nodes: &mut Vec<RawAxNode>) {
    if !nodes.iter().any(is_frame) {
        return;
    }
    let mut ids = Vec::new();
    if let Ok(Ok(t)) = tokio::time::timeout(PER_FRAME, page.execute(GetFrameTreeParams::default())).await {
        child_ids(&t.result.frame_tree, &mut ids);
    }
    ids.truncate(MAX_FRAMES);
    let read = futures::future::join_all(ids.iter().map(|id| async move {
        let one = async {
            let (owner, tree) = futures::join!(
                page.execute(GetFrameOwnerParams::new(id.clone())),
                page.execute(RawGetFullAxTree { depth: None, frame_id: Some(id.clone()) }),
            );
            Some((*owner.ok()?.result.backend_node_id.inner(), parse_nodes(&tree.ok()?.result)))
        };
        tokio::time::timeout(PER_FRAME, one).await.ok().flatten()
    }))
    .await;
    // parents d'abord (ordre de l'arbre) : un cadre imbriqué trouve toujours son élément déjà greffé
    let mut done = std::collections::HashSet::new();
    for (i, (owner, tree)) in read.into_iter().enumerate().filter_map(|(i, r)| Some((i, r?))) {
        if attach(nodes, owner, tree, i) {
            done.insert(owner);
        }
    }
    let lost: Vec<(usize, i64)> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| is_frame(n))
        .filter_map(|(i, n)| n.backend_dom_node_id.filter(|b| !done.contains(b)).map(|b| (i, b)))
        .take(MAX_FRAMES)
        .collect();
    let notes = futures::future::join_all(lost.iter().map(|(_, b)| tokio::time::timeout(PER_FRAME, foreign_host(page, *b)))).await;
    for ((i, _), host) in lost.into_iter().zip(notes) {
        if let Ok(Some(host)) = host {
            let n = &mut nodes[i];
            n.role = FOREIGN.to_string();
            n.name = if n.name.trim().is_empty() { host } else { format!("{} ({host})", n.name.trim()) };
        }
    }
}

fn is_frame(n: &RawAxNode) -> bool {
    n.role == "Iframe" && !n.ignored
}

/// Greffe l'arbre d'un cadre sous son élément. Les identifiants d'accessibilité ne sont uniques que par cadre :
/// ils sont préfixés.
fn attach(nodes: &mut Vec<RawAxNode>, owner: i64, mut tree: Vec<RawAxNode>, index: usize) -> bool {
    let Some(at) = nodes.iter().position(|n| n.backend_dom_node_id == Some(owner) && is_frame(n)) else { return false };
    let host = nodes[at].node_id.clone();
    let name = |id: &str| format!("f{index}:{id}");
    for n in &mut tree {
        n.node_id = name(&n.node_id);
        n.child_ids.iter_mut().for_each(|c| *c = name(c));
        n.parent_id = Some(match &n.parent_id {
            Some(p) => name(p),
            None => {
                nodes[at].child_ids.push(n.node_id.clone());
                host.clone()
            }
        });
    }
    nodes.extend(tree);
    true
}

/// Hôte d'un cadre illisible, s'il est assez grand pour compter (ni mesure d'audience, ni cadre technique).
async fn foreign_host(page: &Page, backend: i64) -> Option<String> {
    let id = BackendNodeId::new(backend);
    let (size, node) = futures::join!(
        page.execute(GetBoxModelParams::builder().backend_node_id(id).build()),
        page.execute(DescribeNodeParams::builder().backend_node_id(id).build()),
    );
    let size = size.ok()?;
    if size.result.model.width < 40 || size.result.model.height < 20 {
        return None;
    }
    let attrs = node.ok()?.result.node.attributes.clone().unwrap_or_default();
    let src = attrs.chunks(2).find(|c| c[0] == "src").and_then(|c| c.get(1))?;
    let url = url::Url::parse(src).or_else(|_| url::Url::parse(&format!("https:{src}"))).ok()?;
    url.host_str().map(String::from)
}

/// Cadres annoncés comme non lus, pour expliquer un élément introuvable.
pub fn unread(nodes: &[RawAxNode]) -> Vec<&str> {
    nodes.iter().filter(|n| n.role == FOREIGN && !n.ignored).map(|n| n.name.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parent: Option<&str>, kids: &[&str], role: &str, backend: i64) -> RawAxNode {
        RawAxNode {
            node_id: id.into(),
            parent_id: parent.map(String::from),
            child_ids: kids.iter().map(|k| k.to_string()).collect(),
            ignored: false,
            role: role.into(),
            name: String::new(),
            backend_dom_node_id: Some(backend),
            state_flags: Vec::new(),
            value: String::new(),
            level: 0,
        }
    }

    #[test]
    fn un_cadre_est_greffe_sous_son_element_sans_collision() {
        let mut nodes = vec![node("1", None, &["2"], "RootWebArea", 1), node("2", Some("1"), &[], "Iframe", 20)];
        // mêmes identifiants d'accessibilité que la page : seul le préfixe les distingue
        let child = vec![node("1", None, &["2"], "RootWebArea", 30), node("2", Some("1"), &[], "Iframe", 31)];
        assert!(attach(&mut nodes, 20, child, 0));
        assert!(attach(&mut nodes, 31, vec![node("1", None, &[], "button", 40)], 1), "cadre imbriqué");
        assert!(!attach(&mut nodes, 99, vec![node("1", None, &[], "button", 41)], 2), "propriétaire inconnu");
        let ids: std::collections::HashSet<&str> = nodes.iter().map(|n| n.node_id.as_str()).collect();
        assert_eq!(ids.len(), nodes.len());
        assert_eq!(nodes[1].child_ids, ["f0:1"]);
        assert_eq!(nodes[3].child_ids, ["f1:1"]);
        assert_eq!(nodes[4].parent_id.as_deref(), Some("f0:2"));
    }
}
