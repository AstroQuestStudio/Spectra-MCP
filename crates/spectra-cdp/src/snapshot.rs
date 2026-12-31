//! Capture de l'état d'une page pour l'agent : branchement CDP du moteur
//! `lens` (rendu compact, refs stables, diff, lecture, recherche).

use anyhow::{Context, Result};
use chromiumoxide::cdp::browser_protocol::accessibility::EnableParams;
use chromiumoxide::page::Page;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use tokio::sync::Mutex as AsyncMutex;

use crate::lens::{self, Line, Mode};
use crate::raw_ax::{parse_nodes, RawAxNode, RawGetFullAxTree};

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotNode {
    pub r#ref: String,
    pub role: String,
    pub name: String,
    pub depth: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub url: String,
    pub title: String,
    pub text: String,
    pub ref_count: usize,
    /// true : `text` est un diff, sans en-tête de page.
    pub is_diff: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a11y_issues: Option<Vec<A11yIssue>>,
}

fn short_url(u: &str) -> String {
    if u.starts_with("data:") {
        return "data:…".to_string();
    }
    if u.chars().count() > 160 {
        return format!("{}…", u.chars().take(160).collect::<String>());
    }
    u.to_string()
}

impl Snapshot {
    /// Sortie texte brute pour l'agent (pas de JSON : les guillemets et les
    /// `\n` échappés coûtent des jetons pour rien).
    pub fn to_text(&self) -> String {
        let mut s = if self.is_diff {
            self.text.clone()
        } else {
            format!("{} — {}\n{}", if self.title.is_empty() { "(sans titre)" } else { &self.title }, short_url(&self.url), self.text)
        };
        if let Some(issues) = &self.a11y_issues {
            if !issues.is_empty() {
                s.push_str("\na11y:");
                for i in issues.iter().take(15) {
                    s.push_str(&format!("\n- {} {}", i.r#ref.as_deref().unwrap_or("?"), i.message));
                }
            }
        }
        s
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct A11yIssue {
    pub r#ref: Option<String>,
    pub rule: String,
    pub message: String,
}

/// Rôles considérés interactifs pour la règle "nom accessible manquant" —
/// même liste que celle utilisée pour décider si un noeud mérite une ref
/// dans le rendu texte (voir `is_interactive_role`), réutilisée ici pour
/// rester cohérente : un élément qu'on laisserait cliquable sans ref serait
/// de toute façon un problème d'accessibilité plus grave encore.
const A11Y_INTERACTIVE_ROLES: &[&str] =
    &["button", "link", "textbox", "checkbox", "radio", "combobox", "searchbox"];

/// Détection WCAG volontairement basique, en post-traitement pur de l'arbre
/// déjà collecté pour le snapshot (aucun appel CDP supplémentaire, donc
/// aucun risque de latence ou de blocage additionnel). Ce n'est PAS un
/// remplacement d'un vrai audit (axe-core, Lighthouse) : ça couvre 2 règles
/// à fort signal et faible taux de faux positifs, pensées comme un premier
/// avertissement pour un agent IA, pas un rapport de conformité.
///
/// Une troisième règle ("image sans texte alternatif") a été implémentée,
/// testée en conditions réelles, puis RETIRÉE : deux itérations de filtrage
/// (parent direct nommé, puis remontée récursive au travers des wrappers de
/// présentation) n'ont pas suffi à éliminer un faux-positif massif (70+
/// occurrences identiques sur une seule page) causé par un motif structurel
/// non identifié dans le temps disponible. Plutôt que de livrer une règle
/// dont le signal est noyé dans le bruit, elle a été retirée — à reprendre
/// en V4 avec une investigation plus poussée (probablement lier l'image à
/// son `backend_dom_node_id` et inspecter le DOM réel plutôt que de remonter
/// l'arbre AX seul).
fn detect_a11y_issues(
    nodes: &[RawAxNode],
    by_id: &HashMap<String, &RawAxNode>,
    ref_by_node_id: &HashMap<String, String>,
) -> Vec<A11yIssue> {
    let mut issues = Vec::new();

    for node in nodes {
        if node.ignored {
            continue;
        }

        // Règle 1: élément interactif sans nom accessible — un bouton ou lien
        // sans texte ni aria-label est inutilisable au clavier/lecteur d'écran,
        // et souvent aussi un piège pour un agent IA qui ne peut pas savoir ce
        // que l'élément fait.
        if A11Y_INTERACTIVE_ROLES.contains(&node.role.as_str()) && node.name.trim().is_empty() {
            issues.push(A11yIssue {
                r#ref: ref_by_node_id.get(&node.node_id).cloned(),
                rule: "missing-accessible-name".to_string(),
                message: format!("Élément \"{}\" interactif sans nom accessible (texte, aria-label, ou alt manquant)", node.role),
            });
        }

        // Règle 3: rôle interactif imbriqué dans un autre rôle interactif —
        // structurellement incohérent en ARIA (ex: un bouton dans un lien) et
        // source de comportement ambigu au clavier/lecteur d'écran.
        if A11Y_INTERACTIVE_ROLES.contains(&node.role.as_str()) {
            if let Some(parent_id) = &node.parent_id {
                if let Some(parent) = by_id.get(parent_id) {
                    if A11Y_INTERACTIVE_ROLES.contains(&parent.role.as_str()) {
                        issues.push(A11yIssue {
                            r#ref: ref_by_node_id.get(&node.node_id).cloned(),
                            rule: "nested-interactive".to_string(),
                            message: format!(
                                "Élément \"{}\" imbriqué dans un élément \"{}\" — structure ARIA ambiguë",
                                node.role, parent.role
                            ),
                        });
                    }
                }
            }
        }
    }

    issues
}


/// `Accessibility.enable` une seule fois par page.
static ENABLED_PAGES: OnceLock<AsyncMutex<HashSet<String>>> = OnceLock::new();

/// Dernier rendu (palier 0) par page, base du diff : URL + lignes.
static LAST_RENDER: OnceLock<AsyncMutex<HashMap<String, (String, Vec<Line>)>>> = OnceLock::new();

fn last_render() -> &'static AsyncMutex<HashMap<String, (String, Vec<Line>)>> {
    LAST_RENDER.get_or_init(|| AsyncMutex::new(HashMap::new()))
}

async fn ensure_accessibility_enabled(page: &Page) -> Result<()> {
    let target = page.target_id().inner().to_string();
    let set = ENABLED_PAGES.get_or_init(|| AsyncMutex::new(HashSet::new()));
    let mut set = set.lock().await;
    if set.contains(&target) {
        return Ok(());
    }
    page.execute(EnableParams::default()).await.context("Accessibility.enable a échoué")?;
    set.insert(target);
    Ok(())
}

/// Arbre d'accessibilité brut (JSON lu à la main : le type de chromiumoxide
/// échoue sur certaines `ignoredReasons`, voir `raw_ax.rs`).
pub async fn fetch_nodes(page: &Page) -> Result<Vec<RawAxNode>> {
    ensure_accessibility_enabled(page).await?;
    let raw = page
        .execute(RawGetFullAxTree::default())
        .await
        .context("Accessibility.getFullAXTree a échoué")?;
    let mut nodes = parse_nodes(&raw.result);
    crate::frames::graft(page, &mut nodes).await;
    Ok(nodes)
}

/// Oublie refs et dernier rendu de la page (navigation vers un autre document).
/// Libère tout ce que le module garde pour une page FERMÉE (refs, dernier rendu, accessibilité activée).
pub async fn release_target(target: &str) {
    crate::refs::reset(target).await;
    last_render().lock().await.remove(target);
    if let Some(set) = ENABLED_PAGES.get() {
        set.lock().await.remove(target);
    }
}

pub async fn tracked_pages() -> usize {
    last_render().lock().await.len()
}

pub async fn forget_page(page: &Page) {
    let target = page.target_id().inner().to_string();
    crate::refs::reset(&target).await;
    last_render().lock().await.remove(&target);
}

#[derive(Debug, Clone)]
pub struct CaptureOpts {
    pub mode: Mode,
    pub max_chars: usize,
    pub diff: bool,
    pub scoped: Option<i64>,
    pub a11y: bool,
}

impl Default for CaptureOpts {
    fn default() -> Self {
        CaptureOpts { mode: Mode::Smart, max_chars: DEFAULT_MAX_CHARS, diff: false, scoped: None, a11y: false }
    }
}

/// ≈ 1 800 jetons : assez pour une page applicative typique, le moteur
/// dégrade par paliers au-delà (voir `lens::render`).
pub const DEFAULT_MAX_CHARS: usize = 4000;

pub async fn capture_page(page: &Page, o: &CaptureOpts) -> Result<Snapshot> {
    let nodes = fetch_nodes(page).await?;
    let url = page.url().await.ok().flatten().unwrap_or_default();
    let title = lens::title_of(&nodes);
    let target = page.target_id().inner().to_string();

    let mut refs = crate::refs::take(&target).await;
    if o.scoped.is_none() {
        let alive: HashSet<i64> = nodes.iter().filter_map(|n| n.backend_dom_node_id).collect();
        refs.reconcile(&alive);
    }
    let out = lens::render(&nodes, &mut refs, o.mode, o.max_chars, o.scoped);

    let a11y_issues = if o.a11y {
        let by_id: HashMap<String, &RawAxNode> = nodes.iter().map(|n| (n.node_id.clone(), n)).collect();
        let mut by_node: HashMap<String, String> = HashMap::new();
        for n in &nodes {
            if let Some(b) = n.backend_dom_node_id {
                if A11Y_INTERACTIVE_ROLES.contains(&n.role.as_str()) && !n.ignored {
                    by_node.insert(n.node_id.clone(), refs.ref_for(b));
                }
            }
        }
        Some(detect_a11y_issues(&nodes, &by_id, &by_node))
    } else {
        None
    };
    let ref_count = refs.len();
    crate::refs::put(&target, refs).await;

    // Le diff ne vaut que pour la page entière (pas pour un sous-arbre).
    let mut text = out.text.clone();
    let mut is_diff = false;
    if o.scoped.is_none() && o.mode != Mode::Read {
        let mut reg = last_render().lock().await;
        if o.diff {
            if let Some((prev_url, prev)) = reg.get(&target) {
                if *prev_url == url {
                    text = lens::diff(prev, &out.baseline);
                    is_diff = true;
                } else {
                    text = format!("→ {url}\n{}", out.text);
                    is_diff = true;
                }
            }
        }
        if o.mode == Mode::Smart || o.mode == Mode::Full {
            reg.insert(target, (url.clone(), out.baseline));
        }
    }
    let _ = out.ui_count;
    Ok(Snapshot { url, title, text, ref_count, is_diff, a11y_issues })
}

/// Texte lisible du contenu principal, paginé : `(texte, reste)` où `reste`
/// est le nombre de caractères non encore lus.
pub async fn read_page(page: &Page, scoped: Option<i64>, offset: usize, max_chars: usize) -> Result<String> {
    let nodes = fetch_nodes(page).await?;
    let mut refs = crate::refs::PageRefs::default();
    let out = lens::render(&nodes, &mut refs, Mode::Read, usize::MAX, scoped);
    let full = out.text;
    let total = full.chars().count();
    if offset >= total {
        return Ok(format!("(fin : {total} car. au total)"));
    }
    let chunk: String = full.chars().skip(offset).take(max_chars).collect();
    let end = offset + chunk.chars().count();
    let mut s = chunk;
    if end < total {
        s.push_str(&format!("\n… suite : read offset={end} ({} car. restants)", total - end));
    }
    Ok(s)
}

/// Recherche ciblée dans toute la page.
pub async fn find_in_page(page: &Page, query: &str, limit: usize, role: Option<&str>) -> Result<String> {
    let nodes = fetch_nodes(page).await?;
    let target = page.target_id().inner().to_string();
    let mut refs = crate::refs::take(&target).await;
    let hits = lens::find(&nodes, &mut refs, query, limit.clamp(1, 40), role, &[]);
    crate::refs::put(&target, refs).await;
    if hits.is_empty() {
        return Ok(format!("aucun résultat pour \"{query}\" — essaie un autre mot, ou snapshot"));
    }
    Ok(hits.into_iter().map(|h| h.text).collect::<Vec<_>>().join("\n"))
}

// ── Anciens points d'entrée (conservés pour les appelants existants) ──

pub async fn capture(page: &Page) -> Result<Snapshot> {
    capture_page(page, &CaptureOpts::default()).await
}

pub async fn capture_with_diff(page: &Page, diff_only: bool) -> Result<Snapshot> {
    capture_page(page, &CaptureOpts { diff: diff_only, ..Default::default() }).await
}

/// Niveaux de détail historiques, ramenés aux modes du moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailLevel {
    Full,
    Compact,
    RefsOnly,
}

impl DetailLevel {
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("full") => DetailLevel::Full,
            Some("refs_only") | Some("brief") => DetailLevel::RefsOnly,
            _ => DetailLevel::Compact,
        }
    }

    pub fn opts(self) -> (Mode, usize) {
        match self {
            DetailLevel::Full => (Mode::Full, usize::MAX),
            DetailLevel::Compact => (Mode::Smart, DEFAULT_MAX_CHARS),
            DetailLevel::RefsOnly => (Mode::Smart, 1800),
        }
    }
}

pub async fn capture_with_diff_detail(page: &Page, diff_only: bool, detail: DetailLevel) -> Result<Snapshot> {
    let (mode, max_chars) = detail.opts();
    capture_page(page, &CaptureOpts { mode, max_chars, diff: diff_only, ..Default::default() }).await
}

pub async fn capture_full(page: &Page, diff_only: bool, check_a11y: bool, detail: DetailLevel) -> Result<Snapshot> {
    let (mode, max_chars) = detail.opts();
    capture_page(page, &CaptureOpts { mode, max_chars, diff: diff_only, a11y: check_a11y, scoped: None }).await
}

pub async fn capture_scoped(page: &Page, diff_only: bool, check_a11y: bool, detail: DetailLevel, root_backend_id: i64) -> Result<Snapshot> {
    let (mode, max_chars) = detail.opts();
    capture_page(page, &CaptureOpts { mode, max_chars, diff: diff_only, a11y: check_a11y, scoped: Some(root_backend_id) }).await
}

/// Backend id du nœud DOM renvoyé par une expression JS (None si null).
pub async fn backend_of_expr(page: &Page, expr: &str) -> Option<i64> {
    use chromiumoxide::cdp::browser_protocol::dom::DescribeNodeParams;
    use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
    let r = page.execute(EvaluateParams::builder().expression(expr).return_by_value(false).build().ok()?).await.ok()?;
    let oid = r.result.result.object_id?;
    let d = page.execute(DescribeNodeParams::builder().object_id(oid).build()).await.ok()?;
    Some(*d.result.node.backend_node_id.inner())
}

/// Mode copilote : où en est l'utilisateur sur cette page (sélection, champ
/// actif, dernier clic, dernière saisie, défilement), avec des refs prêtes à
/// l'emploi.
pub async fn context_page(page: &Page) -> Result<String> {
    let nodes = fetch_nodes(page).await?;
    let target = page.target_id().inner().to_string();
    let mut refs = crate::refs::take(&target).await;
    let url = page.url().await.ok().flatten().unwrap_or_default();
    let title = lens::title_of(&nodes);
    let mut out = vec![format!("{} — {}", if title.is_empty() { "(sans titre)" } else { &title }, short_url(&url))];
    let sel: String = page
        .evaluate("String(getSelection()).slice(0,400)")
        .await
        .ok()
        .and_then(|v| v.into_value().ok())
        .unwrap_or_default();
    if !sel.trim().is_empty() {
        out.push(format!("sélection: \"{}\"", sel.trim().replace('\n', " ")));
    }
    let probes = [
        ("champ actif", "document.activeElement&&document.activeElement!==document.body?document.activeElement:null"),
        ("dernier clic", "(window.__sp&&window.__sp.last.click)||null"),
        ("dernière saisie", "(window.__sp&&window.__sp.last.input)||null"),
    ];
    let mut seen = HashSet::new();
    for (label, expr) in probes {
        if let Some(bid) = backend_of_expr(page, expr).await {
            if let Some(d) = lens::describe(&nodes, &mut refs, bid) {
                if seen.insert(d.clone()) {
                    out.push(format!("{label}: {d}"));
                }
            }
        }
    }
    let pos: String = page
        .evaluate("Math.round(window.scrollY)+'/'+Math.max(0,Math.round(document.documentElement.scrollHeight-window.innerHeight))")
        .await
        .ok()
        .and_then(|v| v.into_value().ok())
        .unwrap_or_default();
    if !pos.is_empty() {
        out.push(format!("défilement: {pos}"));
    }
    crate::refs::put(&target, refs).await;
    Ok(out.join("\n"))
}
