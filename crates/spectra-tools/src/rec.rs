//! Recettes qui s'apprennent : enregistrer un parcours une fois (par l'agent ou par
//! l'utilisateur), le rejouer ensuite en un appel, sans raisonnement donc sans jetons.
//!
//! Une recette est un fichier JSON `.spectra/recipes/<nom>.json`. Les cibles sont
//! décrites par un localisateur durable (rôle, nom, contexte) et non par une ref :
//! elles survivent à un rechargement et se réparent seules quand un libellé bouge un
//! peu. Les secrets ne sont jamais écrits : un champ mot de passe devient
//! `{{password}}`, rempli au rejeu depuis l'environnement.

use anyhow::{bail, Context, Result};
use chromiumoxide::page::Page;
use serde::{Deserialize, Serialize};
use spectra_cdp::params_types::FieldValue;
use spectra_cdp::{actions, lens, snapshot};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Target {
    #[serde(default)]
    pub role: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ctx: String,
}

impl Target {
    /// Libellé de recherche : `Contexte > Nom` quand il y a un contexte.
    pub fn key(&self) -> String {
        if self.ctx.is_empty() {
            self.name.clone()
        } else {
            format!("{} > {}", self.ctx, self.name)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Step {
    /// nav | click | hover | fill | select | check | press | wait | expect
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub k: Option<String>,
    /// Étape facultative : si la cible n'existe pas, on passe (bandeau cookies, fenêtre d'accueil).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opt: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Checks {
    /// Échec si des erreurs console (error) apparaissent pendant le parcours.
    #[serde(default = "yes")]
    pub console_errors: bool,
    /// Lancer l'audit accessibilité/performance à la fin.
    #[serde(default)]
    pub audit: bool,
    /// Comparer l'écran final à cette référence visuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual: Option<String>,
}

fn yes() -> bool {
    true
}

impl Default for Checks {
    fn default() -> Self {
        Checks { console_errors: true, audit: false, visual: None }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Recipe {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_url: Option<String>,
    pub steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vars: Vec<String>,
    #[serde(default)]
    pub checks: Checks,
}

// ───────────────────────── fichiers ─────────────────────────

pub fn recipes_dir(project_dir: &str) -> PathBuf {
    PathBuf::from(project_dir).join(".spectra").join("recipes")
}

fn safe(name: &str) -> String {
    spectra_cdp::names::safe_file_stem(name)
}

pub fn save(project_dir: &str, r: &Recipe) -> Result<PathBuf> {
    let dir = recipes_dir(project_dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", safe(&r.name)));
    std::fs::write(&path, serde_json::to_string_pretty(r)?)?;
    Ok(path)
}

pub fn load(project_dir: &str, name: &str) -> Result<Recipe> {
    let path = recipes_dir(project_dir).join(format!("{}.json", safe(name)));
    let text = std::fs::read_to_string(&path).with_context(|| format!("recette « {name} » introuvable ({})", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("recette « {name} » illisible"))
}

pub fn list(project_dir: &str) -> Vec<(String, usize, String)> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(recipes_dir(project_dir)) {
        for e in rd.flatten() {
            if e.path().extension().map_or(false, |x| x == "json") {
                if let Ok(t) = std::fs::read_to_string(e.path()) {
                    if let Ok(r) = serde_json::from_str::<Recipe>(&t) {
                        v.push((r.name.clone(), r.steps.len(), r.description.clone()));
                    }
                }
            }
        }
    }
    v.sort();
    v
}

pub fn delete(project_dir: &str, name: &str) -> Result<()> {
    let path = recipes_dir(project_dir).join(format!("{}.json", safe(name)));
    std::fs::remove_file(&path).with_context(|| format!("recette « {name} » introuvable"))
}

// ───────────────────────── lecture humaine ─────────────────────────

pub fn describe(s: &Step) -> String {
    let t = |t: &Option<Target>| match t {
        Some(t) => {
            let role = if t.role.is_empty() { String::new() } else { format!("{} ", t.role) };
            let ctx = if t.ctx.is_empty() { String::new() } else { format!(" ({})", t.ctx) };
            format!("{role}« {} »{ctx}", t.name)
        }
        None => String::new(),
    };
    let cut = |v: &Option<String>| {
        let v = v.clone().unwrap_or_default();
        if v.chars().count() > 40 { format!("{}…", v.chars().take(40).collect::<String>()) } else { v }
    };
    match s.op.as_str() {
        "nav" => format!("aller à {}", s.url.clone().unwrap_or_default()),
        "click" => format!("cliquer {}", t(&s.t)),
        "hover" => format!("survoler {}", t(&s.t)),
        "fill" if matches!(s.v.as_deref(), Some("oui" | "non" | "true" | "false")) => {
            format!("{} {}", if matches!(s.v.as_deref(), Some("non" | "false")) { "décocher" } else { "cocher" }, t(&s.t))
        }
        "fill" => format!("saisir « {} » dans {}", cut(&s.v), t(&s.t)),
        "select" => format!("choisir « {} » dans {}", cut(&s.v), t(&s.t)),
        "check" => format!("{} {}", if matches!(s.v.as_deref(), Some("non")) { "décocher" } else { "cocher" }, t(&s.t)),
        "press" => format!("touche {}", s.k.clone().unwrap_or_default()),
        "wait" => format!("attendre « {} »", cut(&s.v)),
        "expect" => format!("vérifier « {} »", cut(&s.v)),
        "expect_not" => format!("vérifier l'absence de « {} »", cut(&s.v)),
        o => o.to_string(),
    }
}

pub fn show(r: &Recipe) -> String {
    let mut s = format!("recette « {} » — {} étape(s)", r.name, r.steps.len());
    if !r.vars.is_empty() {
        s.push_str(&format!(" · variables: {}", r.vars.join(", ")));
    }
    if let Some(u) = &r.start_url {
        s.push_str(&format!("\n départ: {u}"));
    }
    for (i, st) in r.steps.iter().enumerate() {
        s.push_str(&format!("\n {:>2}. {}", i + 1, describe(st)));
    }
    s
}

// ───────────────────────── variables ─────────────────────────

fn placeholders_in(s: &str, out: &mut BTreeSet<String>) {
    let mut rest = s;
    while let Some(i) = rest.find("{{") {
        let after = &rest[i + 2..];
        if let Some(j) = after.find("}}") {
            let name = after[..j].trim();
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                out.insert(name.to_string());
            }
            rest = &after[j + 2..];
        } else {
            break;
        }
    }
}

pub fn placeholders(r: &Recipe) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for st in &r.steps {
        for v in [&st.v, &st.url].into_iter().flatten() {
            placeholders_in(v, &mut out);
        }
    }
    if let Some(u) = &r.start_url {
        placeholders_in(u, &mut out);
    }
    out
}

/// Valeur d'une variable : argument explicite, puis `SPECTRA_VAR_<NOM>`, `SPECTRA_TEST_<NOM>`
/// (convention des anciens parcours : SPECTRA_TEST_EMAIL / SPECTRA_TEST_PASSWORD), `AQ_TEST_<NOM>`.
fn var_value(name: &str, args: &HashMap<String, String>) -> Option<String> {
    if let Some(v) = args.get(name) {
        return Some(v.clone());
    }
    let up = name.to_uppercase();
    ["SPECTRA_VAR_", "SPECTRA_TEST_", "AQ_TEST_"].iter().find_map(|p| std::env::var(format!("{p}{up}")).ok())
}

fn substitute(s: &str, vals: &HashMap<String, String>) -> String {
    let mut out = s.to_string();
    for (k, v) in vals {
        out = out.replace(&format!("{{{{{k}}}}}"), v);
    }
    out
}

/// Recette avec toutes ses variables remplacées ; erreur listant celles qui manquent.
pub fn resolve_vars(r: &Recipe, args: &HashMap<String, String>) -> Result<Recipe> {
    let needed = placeholders(r);
    let mut vals = HashMap::new();
    let mut missing = Vec::new();
    for n in &needed {
        match var_value(n, args) {
            Some(v) => {
                vals.insert(n.clone(), v);
            }
            None => missing.push(n.clone()),
        }
    }
    if !missing.is_empty() {
        bail!(
            "variables manquantes : {} (donne-les en args, ou via SPECTRA_TEST_<NOM> / SPECTRA_VAR_<NOM> / AQ_TEST_<NOM>)",
            missing.join(", ")
        );
    }
    let mut out = r.clone();
    for st in &mut out.steps {
        st.v = st.v.as_ref().map(|v| substitute(v, &vals));
        st.url = st.url.as_ref().map(|v| substitute(v, &vals));
    }
    out.start_url = out.start_url.as_ref().map(|v| substitute(v, &vals));
    Ok(out)
}

// ───────────────────────── enregistrement ─────────────────────────

pub struct Recording {
    pub name: String,
    pub description: String,
    pub start_url: Option<String>,
    pub steps: Vec<Step>,
    pub vars: BTreeSet<String>,
    pub poll: Option<tokio::task::JoinHandle<()>>,
}

pub type Recorders = Arc<Mutex<HashMap<String, Recording>>>;

impl Recording {
    pub fn new(name: &str, start_url: Option<String>) -> Self {
        Recording { name: name.to_string(), description: String::new(), start_url, steps: Vec::new(), vars: BTreeSet::new(), poll: None }
    }

    /// Ajoute une étape ; une saisie répétée dans le même champ remplace la précédente.
    pub fn push(&mut self, step: Step) {
        if step.op == "fill" {
            if let Some(last) = self.steps.last_mut() {
                if last.op == "fill" && last.t == step.t {
                    last.v = step.v;
                    return;
                }
            }
        }
        if let Some(v) = &step.v {
            placeholders_in(v, &mut self.vars);
        }
        self.steps.push(step);
    }

    pub fn finish(mut self, replace: &HashMap<String, String>) -> Recipe {
        for st in &mut self.steps {
            if let Some(v) = &mut st.v {
                for (literal, var) in replace {
                    if !literal.is_empty() && v.contains(literal.as_str()) {
                        *v = v.replace(literal.as_str(), &format!("{{{{{var}}}}}"));
                        self.vars.insert(var.clone());
                    }
                }
            }
        }
        if let Some(h) = self.poll.take() {
            h.abort();
        }
        if self.steps.first().map_or(false, |s| s.op == "nav") {
            self.start_url = None;
        }
        Recipe {
            name: self.name,
            description: self.description,
            start_url: self.start_url,
            steps: self.steps,
            vars: self.vars.into_iter().collect(),
            checks: Checks::default(),
        }
    }
}

/// Localisateur d'un élément (par backend id), pour l'enregistrement.
pub async fn locator_for(page: &Page, backend_id: i64) -> Option<Target> {
    let nodes = snapshot::fetch_nodes(page).await.ok()?;
    let (role, name, ctx) = lens::locator_of(&nodes, backend_id)?;
    (!name.is_empty()).then_some(Target { role, name, ctx })
}

#[derive(Deserialize)]
struct UserEv {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    it: String,
    #[serde(default)]
    checked: bool,
    #[serde(default)]
    sel: String,
}

/// Convertit un geste de l'utilisateur en étape (None = on l'ignore).
fn step_of_user_event(e: &UserEv, t: Target) -> Option<Step> {
    let is_text_input = e.tag == "TEXTAREA" || (e.tag == "INPUT" && !matches!(e.it.as_str(), "checkbox" | "radio" | "file" | "button" | "submit" | "reset" | "image"));
    match e.kind.as_str() {
        "click" => {
            let click_input = e.tag == "INPUT" && matches!(e.it.as_str(), "button" | "submit" | "reset" | "image");
            if matches!(e.tag.as_str(), "SELECT" | "OPTION" | "LABEL" | "TEXTAREA") || (e.tag == "INPUT" && !click_input) {
                return None; // couvert par input / change
            }
            Some(Step { op: "click".into(), t: Some(t), ..Default::default() })
        }
        "input" if is_text_input => {
            let v = if e.it == "password" { "{{password}}".to_string() } else { e.value.clone() };
            Some(Step { op: "fill".into(), t: Some(t), v: Some(v), ..Default::default() })
        }
        "change" if e.tag == "SELECT" => Some(Step { op: "select".into(), t: Some(t), v: Some(e.sel.clone()), ..Default::default() }),
        "change" if e.tag == "INPUT" && e.it == "checkbox" => {
            Some(Step { op: "check".into(), t: Some(t), v: Some(if e.checked { "oui" } else { "non" }.into()), ..Default::default() })
        }
        "change" if e.tag == "INPUT" && e.it == "radio" => Some(Step { op: "check".into(), t: Some(t), v: Some("oui".into()), ..Default::default() }),
        "key" => Some(Step { op: "press".into(), k: Some(e.key.clone()), ..Default::default() }),
        _ => None,
    }
}

/// Lit les gestes de l'utilisateur depuis le dernier passage ; renvoie les étapes.
async fn poll_user_events(page: &Page, cursor: &mut usize) -> Vec<Step> {
    let js = format!(
        "JSON.stringify((window.__sp&&window.__sp.evq||[]).slice({cursor}).map(e=>({{type:e.type,value:e.value,key:e.key,tag:(e.el&&e.el.tagName)||'',it:(e.el&&e.el.type)||'',checked:!!(e.el&&e.el.checked),sel:(e.el&&e.el.tagName==='SELECT'&&e.el.selectedOptions[0])?e.el.selectedOptions[0].text:''}})))"
    );
    let Ok(v) = page.evaluate(js).await else { return Vec::new() };
    let Ok(s) = v.into_value::<String>() else { return Vec::new() };
    let Ok(evs) = serde_json::from_str::<Vec<UserEv>>(&s) else { return Vec::new() };
    if evs.is_empty() {
        return Vec::new();
    }
    let Ok(nodes) = snapshot::fetch_nodes(page).await else {
        *cursor += evs.len();
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, e) in evs.iter().enumerate() {
        let idx = *cursor + k;
        if e.kind == "key" {
            if let Some(st) = step_of_user_event(e, Target::default()) {
                out.push(st);
            }
            continue;
        }
        let Some(bid) = snapshot::backend_of_expr(page, &format!("window.__sp.evq[{idx}].el")).await else { continue };
        let Some((role, name, ctx)) = lens::locator_of(&nodes, bid) else { continue };
        if name.is_empty() {
            continue;
        }
        if let Some(st) = step_of_user_event(e, Target { role, name, ctx }) {
            out.push(st);
        }
    }
    *cursor += evs.len();
    out
}

/// Tâche de fond : tant que la recette est en cours d'enregistrement, ajoute les
/// gestes de l'utilisateur (pas ceux de l'agent) toutes les 600 ms.
pub fn spawn_user_poll(recorders: Recorders, project: String, page: Page) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _ = page.evaluate("window.__sp&&(window.__sp.rec=true,window.__sp.evq.length=0)").await;
        let mut cursor = 0usize;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            let steps = poll_user_events(&page, &mut cursor).await;
            let mut g = recorders.lock().await;
            match g.get_mut(&project) {
                Some(rec) => {
                    for s in steps {
                        rec.push(s);
                    }
                }
                None => break,
            }
        }
        let _ = page.evaluate("window.__sp&&(window.__sp.rec=false)").await;
    })
}

// ───────────────────────── rejeu ─────────────────────────

pub struct StepFail {
    pub index: usize,
    pub desc: String,
    pub reason: String,
    pub near: Vec<String>,
    pub state: String,
    pub target: Option<String>,
}

pub struct ReplayReport {
    pub name: String,
    pub done: usize,
    pub total: usize,
    pub ms: u128,
    pub healed: Vec<String>,
    pub fail: Option<StepFail>,
    pub console_errors: Vec<String>,
    pub http_errors: Vec<String>,
    /// Erreurs console venant uniquement de scripts d'un autre domaine (publicités, mesure) : signalées, pas bloquantes.
    pub third_party: Vec<String>,
    pub check_console: bool,
}

/// Nom d'hôte d'une URL (sans port).
fn host_of(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let h = rest.split(['/', '?', '#']).next()?;
    Some(h.split('@').last()?.split(':').next()?.to_lowercase())
}

/// L'erreur ne mentionne que des URL d'AUTRES domaines que la page (script tiers).
pub fn is_third_party(text: &str, page_host: &str) -> bool {
    let hosts: Vec<String> = text.split_whitespace().filter(|w| w.contains("://")).filter_map(|w| host_of(w.trim_matches(|c: char| "()[]'\",".contains(c)))).collect();
    if hosts.is_empty() || page_host.is_empty() {
        return false;
    }
    let same = |h: &str| h == page_host || h.ends_with(&format!(".{page_host}")) || page_host.ends_with(&format!(".{h}"));
    !hosts.iter().any(|h| same(h))
}

impl ReplayReport {
    /// Réussi = toutes les étapes, et (si demandé) aucune erreur console ni HTTP ≥ 500.
    pub fn passed(&self) -> bool {
        self.fail.is_none()
            && (!self.check_console || self.console_errors.is_empty())
            && !self.http_errors.iter().any(|e| e.starts_with('5'))
    }

    pub fn text(&self) -> String {
        let secs = self.ms as f64 / 1000.0;
        let mut s = match &self.fail {
            None if self.passed() => format!("ok « {} » {}/{} étapes · {secs:.1} s", self.name, self.done, self.total),
            None => format!("ÉCHEC « {} » {}/{} étapes ok mais erreurs détectées · {secs:.1} s", self.name, self.done, self.total),
            Some(f) => {
                let mut t = format!("ÉCHEC « {} » étape {}/{} [{}] : {}", self.name, f.index + 1, self.total, f.desc, f.reason);
                if !f.near.is_empty() {
                    t.push_str(&format!("\n  proches: {}", f.near.join(" ")));
                }
                if !f.state.is_empty() {
                    t.push_str(&format!("\n  état:\n{}", indent(&f.state, "    ")));
                }
                t
            }
        };
        for h in &self.healed {
            s.push_str(&format!("\n  ~ {h}"));
        }
        if !self.console_errors.is_empty() {
            s.push_str(&format!("\n  ⚠ {} erreur(s) console : {}", self.console_errors.len(), self.console_errors.iter().take(3).cloned().collect::<Vec<_>>().join(" | ")));
        }
        if !self.third_party.is_empty() {
            s.push_str(&format!("\n  ℹ {} erreur(s) de scripts tiers ignorée(s)", self.third_party.len()));
        }
        if !self.http_errors.is_empty() {
            s.push_str(&format!("\n  ⚠ {} requête(s) en erreur : {}", self.http_errors.len(), self.http_errors.iter().take(4).cloned().collect::<Vec<_>>().join(" | ")));
        }
        s
    }
}

fn indent(s: &str, pad: &str) -> String {
    s.lines().map(|l| format!("{pad}{l}")).collect::<Vec<_>>().join("\n")
}

const STOP: &[&str] = &["le", "la", "les", "de", "du", "des", "un", "une", "et", "au", "aux", "the", "an", "of", "to", "your", "votre", "mon", "ma"];

/// Mots dont la présence change le sens d'une action : une cible réparée ne doit
/// JAMAIS en gagner un que la cible enregistrée n'avait pas (« Supprimer » ne
/// devient pas « Supprimer le compte »).
const DESTRUCTIVE: &[&str] = &[
    "supprimer", "delete", "effacer", "remove", "resilier", "desactiver", "deactivate", "purger", "vider", "reinitialiser", "reset", "revoquer", "revoke",
];

fn tokens(s: &str) -> BTreeSet<String> {
    lens::norm(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() > 1 && !STOP.contains(t))
        .map(String::from)
        .collect()
}

fn is_destructive(s: &str) -> bool {
    tokens(s).iter().any(|t| DESTRUCTIVE.contains(&t.as_str()))
}

/// Réparation interdite dès qu'une action destructrice est en jeu (des deux côtés) :
/// « Supprimer » ne devient jamais « Supprimer le compte ». Seule l'égalité passe.
fn risky_heal(recorded: &str, found: &str) -> bool {
    let n = |x: &str| lens::norm(x).split_whitespace().collect::<Vec<_>>().join(" ");
    (is_destructive(recorded) || is_destructive(found)) && n(recorded) != n(found)
}

/// Ressemblance de deux libellés (0..1) : mots communs / mots au total (sans mots vides).
pub fn similarity(a: &str, b: &str) -> f64 {
    let (ta, tb) = (tokens(a), tokens(b));
    if ta.is_empty() || tb.is_empty() {
        return if lens::norm(a) == lens::norm(b) { 1.0 } else { 0.0 };
    }
    let common = ta.intersection(&tb).count() as f64;
    common / ta.union(&tb).count() as f64
}

async fn expect_text(page: &Page, text: &str, timeout_ms: u64) -> bool {
    let want = serde_json::to_string(&lens::norm(text)).unwrap_or_default();
    let js = format!("(document.body?document.body.innerText:'').toLowerCase().normalize('NFD').replace(/[\\u0300-\\u036f]/g,'').replace(/\\s+/g,' ').includes({want}.replace(/\\s+/g,' '))");
    let start = Instant::now();
    loop {
        if page.evaluate(js.clone()).await.ok().and_then(|v| v.into_value::<bool>().ok()).unwrap_or(false) {
            return true;
        }
        if start.elapsed().as_millis() as u64 >= timeout_ms {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
}

const CONSENT: &[&str] = &["tout refuser", "tout accepter", "accepter", "refuser", "accept all", "reject all", "accept", "reject", "j'accepte", "fermer", "close", "no thanks", "plus tard", "later", "ok"];

/// Étape facultative : marquée telle quelle, ou clic sur un bouton de consentement/fermeture.
pub fn is_optional(st: &Step) -> bool {
    if st.opt {
        return true;
    }
    st.op == "click" && st.t.as_ref().map_or(false, |t| {
        let n = lens::norm(&t.name);
        let n = n.trim();
        CONSENT.iter().any(|c| n == *c) && matches!(t.role.as_str(), "button" | "link" | "")
    })
}

/// Exécute une étape. Renvoie une note de réparation éventuelle.
async fn run_step(page: &Page, st: &Step) -> Result<Option<String>> {
    match st.op.as_str() {
        "nav" => {
            let url = st.url.clone().unwrap_or_default();
            match url.as_str() {
                "back" | "forward" => {
                    page.evaluate(format!("history.go({})", if url == "back" { -1 } else { 1 })).await.ok();
                }
                "reload" => {
                    page.reload().await?;
                }
                _ => {
                    page.goto(&url).await.with_context(|| format!("page.goto({url}) a échoué"))?;
                }
            }
            snapshot::forget_page(page).await;
            page.wait_for_navigation().await.ok();
            actions::settle(page, 4000).await;
            Ok(None)
        }
        "click" | "hover" => {
            let t = st.t.clone().context("étape sans cible")?;
            let (id, _role, _checked, got) = actions::resolve_label(page, &t.key(), Some(&t.role)).await.map_err(|_| anyhow::anyhow!("cible introuvable"))?;
            let sim = similarity(&t.name, &got);
            if sim < 0.5 {
                bail!("cible introuvable (le plus proche : « {got} », trop différent)");
            }
            if risky_heal(&t.name, &got) {
                bail!("cible introuvable (le plus proche, « {got} », est une action destructrice : pas de réparation automatique)");
            }
            if st.op == "click" {
                actions::click_backend_node(page, id).await?;
            } else {
                actions::hover_backend_node(page, id).await?;
            }
            Ok((sim < 1.0 && lens::norm(&t.name) != lens::norm(&got)).then(|| format!("« {} » → « {got} » (cible réparée)", t.name)))
        }
        "fill" | "select" | "check" => {
            let t = st.t.clone().context("étape sans cible")?;
            let r = actions::fill_form(page, &[FieldValue { r#ref: t.key(), value: st.v.clone().unwrap_or_default() }], true).await?;
            if r.starts_with("ERR") {
                bail!("{}", r.lines().next().unwrap_or("champ introuvable").trim_start_matches("ERR ").to_string());
            }
            Ok(None)
        }
        "press" => {
            actions::press_key(page, st.k.as_deref().unwrap_or("Enter"), None).await?;
            Ok(None)
        }
        "wait" => {
            let text = st.v.clone().unwrap_or_default();
            let r = actions::wait_for(page, Some(&text), None, 8000).await?;
            if r.starts_with("TIMEOUT") {
                bail!("texte « {text} » jamais apparu");
            }
            Ok(None)
        }
        "expect" => {
            let text = st.v.clone().unwrap_or_default();
            if !expect_text(page, &text, 4000).await {
                bail!("texte attendu absent : « {text} »");
            }
            Ok(None)
        }
        "expect_not" => {
            let text = st.v.clone().unwrap_or_default();
            if expect_text(page, &text, 600).await {
                bail!("texte présent alors qu'il ne devrait pas : « {text} »");
            }
            Ok(None)
        }
        other => bail!("étape inconnue « {other} »"),
    }
}

/// Rejoue une recette (variables déjà résolues) dans l'onglet donné.
pub async fn replay(page: &Page, recipe: &Recipe) -> ReplayReport {
    replay_ex(page, recipe, None).await
}

/// Comme `replay`, avec un collecteur de preuves (captures avant/après chaque étape : `browser_prove`).
pub async fn replay_ex(page: &Page, recipe: &Recipe, mut proof: Option<&mut crate::proof::Collector>) -> ReplayReport {
    let start = Instant::now();
    let console_mark = spectra_cdp::console::now_ms();
    let net_mark = match spectra_cdp::observers::network_buffer_for(page).await {
        Some(b) => b.lock().await.mark(),
        None => 0,
    };
    let mut rep = ReplayReport {
        name: recipe.name.clone(),
        done: 0,
        total: recipe.steps.len() + usize::from(recipe.start_url.is_some()),
        ms: 0,
        healed: Vec::new(),
        fail: None,
        console_errors: Vec::new(),
        http_errors: Vec::new(),
        third_party: Vec::new(),
        check_console: recipe.checks.console_errors,
    };
    let mut all: Vec<Step> = Vec::new();
    if let Some(u) = &recipe.start_url {
        all.push(Step { op: "nav".into(), url: Some(u.clone()), ..Default::default() });
    }
    all.extend(recipe.steps.iter().cloned());

    for (i, st) in all.iter().enumerate() {
        let step_start = Instant::now();
        // une première tentative, puis une seconde après une courte pause (page qui finit de se monter)
        let mut res = run_step(page, st).await;
        if res.is_err() && is_optional(st) {
            // cible absente : on passe sans bruit
            rep.done += 1;
            if let Some(p) = proof.as_deref_mut() {
                p.step_done(page, i, &st.op, describe(st), true, true, None, None, step_start.elapsed().as_millis() as u64).await;
            }
            continue;
        }
        if res.is_err() && matches!(st.op.as_str(), "click" | "hover" | "fill" | "select" | "check") {
            actions::settle(page, 1200).await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            res = run_step(page, st).await;
        }
        match res {
            Ok(note) => {
                if let Some(n) = &note {
                    rep.healed.push(format!("étape {} : {n}", i + 1));
                }
                rep.done += 1;
                actions::settle(page, 600).await;
                if let Some(p) = proof.as_deref_mut() {
                    p.step_done(page, i, &st.op, describe(st), true, false, None, note, step_start.elapsed().as_millis() as u64).await;
                }
            }
            Err(e) => {
                if let Some(p) = proof.as_deref_mut() {
                    p.step_done(page, i, &st.op, describe(st), false, false, Some(e.to_string()), None, step_start.elapsed().as_millis() as u64).await;
                }
                let near = match &st.t {
                    Some(t) => actions::near_label(page, &t.name, 3).await,
                    None => Vec::new(),
                };
                let state = snapshot::capture_page(page, &snapshot::CaptureOpts { max_chars: 900, ..Default::default() })
                    .await
                    .map(|s| s.to_text())
                    .unwrap_or_default();
                rep.fail = Some(StepFail { index: i, desc: describe(st), reason: e.to_string(), near, state, target: st.t.as_ref().map(|t| t.name.clone()).or_else(|| matches!(st.op.as_str(), "expect" | "expect_not").then(|| st.v.clone()).flatten()) });
                break;
            }
        }
    }
    rep.ms = start.elapsed().as_millis();

    // erreurs vues pendant le parcours
    let page_host = page.url().await.ok().flatten().and_then(|u| host_of(&u)).unwrap_or_default();
    if let Some(buf) = spectra_cdp::observers::console_buffer_for(page).await {
        let msgs = buf.lock().await.messages(Some(spectra_cdp::console::ConsoleLevel::Error), Some(console_mark));
        for m in msgs {
            let t = m.text.replace('\n', " ");
            if t.contains("favicon") || t.contains("ERR_BLOCKED_BY_CLIENT") {
                continue;
            }
            let short: String = t.chars().take(140).collect();
            if is_third_party(&t, &page_host) {
                rep.third_party.push(short);
            } else {
                rep.console_errors.push(short);
            }
        }
    }
    if let Some(b) = spectra_cdp::observers::network_buffer_for(page).await {
        for (status, method, url) in b.lock().await.errors_since(net_mark) {
            if url.contains("favicon") {
                continue;
            }
            let u: String = url.chars().skip_while(|c| *c != '/').skip(2).collect::<String>();
            let path = u.splitn(2, '/').nth(1).map(|p| format!("/{p}")).unwrap_or(u.clone());
            let path: String = path.chars().take(70).collect();
            rep.http_errors.push(format!("{} {} {}", status.map_or("ÉCHEC".to_string(), |s| s.to_string()), method, path));
        }
    }
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(role: &str, name: &str, ctx: &str) -> Target {
        Target { role: role.into(), name: name.into(), ctx: ctx.into() }
    }

    #[test]
    fn cle_de_recherche() {
        assert_eq!(t("radio", "Paris", "Capitale").key(), "Capitale > Paris");
        assert_eq!(t("button", "Valider", "").key(), "Valider");
    }

    #[test]
    fn variables_remplacees_et_manquantes_listees() {
        let r = Recipe {
            name: "x".into(),
            steps: vec![Step { op: "fill".into(), t: Some(t("textbox", "Email", "")), v: Some("{{zz_var_test}}".into()), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(placeholders(&r).into_iter().collect::<Vec<_>>(), vec!["zz_var_test"]);
        let mut args = HashMap::new();
        assert!(resolve_vars(&r, &args).unwrap_err().to_string().contains("zz_var_test"));
        args.insert("zz_var_test".to_string(), "a@b.fr".to_string());
        assert_eq!(resolve_vars(&r, &args).unwrap().steps[0].v.as_deref(), Some("a@b.fr"));
    }

    #[test]
    fn enregistrement_fusionne_les_saisies_et_masque_les_secrets() {
        let mut rec = Recording::new("login", None);
        let champ = t("textbox", "Email", "");
        rec.push(Step { op: "fill".into(), t: Some(champ.clone()), v: Some("m".into()), ..Default::default() });
        rec.push(Step { op: "fill".into(), t: Some(champ.clone()), v: Some("alice@exemple.test".into()), ..Default::default() });
        rec.push(Step { op: "fill".into(), t: Some(t("textbox", "Mot de passe", "")), v: Some("{{password}}".into()), ..Default::default() });
        assert_eq!(rec.steps.len(), 2);
        let mut remp = HashMap::new();
        remp.insert("alice@exemple.test".to_string(), "email".to_string());
        let r = rec.finish(&remp);
        assert_eq!(r.steps[0].v.as_deref(), Some("{{email}}"));
        assert_eq!(r.vars, vec!["email".to_string(), "password".to_string()]);
        assert!(!serde_json::to_string(&r).unwrap().contains("alice@exemple.test"));
    }

    #[test]
    fn scripts_tiers_reconnus() {
        assert!(is_third_party("Error: x at https://media.ethicalads.io/a.js:1:2", "www.python.org"));
        assert!(!is_third_party("TypeError: y is undefined", "www.python.org"));
        assert!(!is_third_party("Error at https://api.astroquest.fr/rest/v1/x", "astroquest.fr"));
        assert!(!is_third_party("Failed https://astroquest.fr/a.js", "www.astroquest.fr"));
    }

    #[test]
    fn gestes_utilisateur_convertis() {
        let ev = |kind: &str, tag: &str, it: &str| UserEv { kind: kind.into(), value: "v".into(), key: String::new(), tag: tag.into(), it: it.into(), checked: true, sel: "Expert".into() };
        let cible = || t("x", "y", "");
        assert_eq!(step_of_user_event(&ev("click", "BUTTON", ""), cible()).unwrap().op, "click");
        assert!(step_of_user_event(&ev("click", "INPUT", "checkbox"), cible()).is_none());
        assert_eq!(step_of_user_event(&ev("click", "INPUT", "submit"), cible()).unwrap().op, "click");
        assert_eq!(step_of_user_event(&ev("input", "INPUT", "password"), cible()).unwrap().v.as_deref(), Some("{{password}}"));
        assert_eq!(step_of_user_event(&ev("change", "SELECT", ""), cible()).unwrap().v.as_deref(), Some("Expert"));
        assert_eq!(step_of_user_event(&ev("change", "INPUT", "checkbox"), cible()).unwrap().v.as_deref(), Some("oui"));
    }

    #[test]
    fn ressemblance_des_libelles() {
        assert!(similarity("Valider", "Valider le devis") >= 0.5);
        assert!(similarity("Valider", "Supprimer") < 0.5);
        assert_eq!(similarity("Se connecter", "se  connecter"), 1.0);
        // une réparation ne doit jamais gagner un mot destructeur
        assert!(risky_heal("Supprimer", "Supprimer le compte"));
        assert!(risky_heal("Valider", "Supprimer le devis"));
        assert!(!risky_heal("Valider", "Valider le devis"));
        assert!(!risky_heal("Supprimer le brouillon", "supprimer le  brouillon"));
    }

    #[test]
    fn rapport_lisible() {
        let r = ReplayReport {
            name: "login".into(),
            done: 3,
            total: 5,
            ms: 1800,
            healed: vec![],
            fail: Some(StepFail { index: 3, desc: "cliquer button « Valider »".into(), reason: "cible introuvable".into(), near: vec!["[e4 button Envoyer]".into()], state: "# Page".into(), target: None }),
            console_errors: vec![],
            http_errors: vec![],
            third_party: vec![],
            check_console: true,
        };
        let s = r.text();
        assert!(s.contains("étape 4/5") && s.contains("proches: [e4 button Envoyer]"));
        assert!(!r.passed());
    }
}

/// Cible d'un champ de `browser_fill_form` : une ref (→ localisateur) ou un libellé.
pub async fn target_for_field(page: &Page, key: &str) -> Option<Target> {
    let k = key.trim().trim_start_matches('[').trim_end_matches(']');
    if k.len() > 1 && k.starts_with('e') && k[1..].chars().all(|c| c.is_ascii_digit()) {
        let id = spectra_cdp::resolve_ref(page, k).await.ok()?;
        return locator_for(page, id).await;
    }
    let (ctx, name) = match key.split_once('>') {
        Some((c, n)) => (c.trim().to_string(), n.trim().to_string()),
        None => (String::new(), key.trim().to_string()),
    };
    Some(Target { role: String::new(), name, ctx })
}

/// Rejoue une recette de bout en bout : variables, parcours, contrôles de fin
/// (audit, référence visuelle) et, en cas d'échec, le code probablement concerné (Cortex).
/// Renvoie le rapport et un texte complémentaire.
pub async fn run_full(
    session: &crate::scope::Scoped,
    project_dir: &str,
    name: &str,
    args: &HashMap<String, String>,
    page_id: Option<&str>,
) -> Result<(ReplayReport, String)> {
    let recipe = load(project_dir, name)?;
    let resolved = resolve_vars(&recipe, args)?;
    let dir = project_dir.to_string();
    let (rep, mut extras) = session
        .with_page(page_id, move |page| async move {
            let rep = replay(&page, &resolved).await;
            let mut extras = String::new();
            if rep.fail.is_none() {
                if resolved.checks.audit {
                    if let Ok(a) = spectra_cdp::audit::audit_page(&page, &spectra_cdp::audit::AuditOpts { a11y: true, perf: true }).await {
                        extras.push_str(&a.text);
                    }
                }
                if let Some(v) = &resolved.checks.visual {
                    let _ = page.bring_to_front().await;
                    let o = spectra_cdp::visual::VisualOpts { project_dir: &dir, name: v, r#ref: None, full_page: false, tolerance: 18.0, ignore_refs: vec![] };
                    match spectra_cdp::visual::compare_with_baseline(&page, &o).await {
                        Ok(r) => {
                            if !extras.is_empty() {
                                extras.push('\n');
                            }
                            extras.push_str(&r.text);
                        }
                        Err(e) => extras.push_str(&format!("visuel: {e}")),
                    }
                }
            }
            Ok((rep, extras))
        })
        .await?;
    if let Some(f) = &rep.fail {
        if let Some(t) = &f.target {
            let code = crate::cortex::lookup(project_dir, &spectra_cdp::source::SourceHints::default(), Some(t)).await;
            if !code.is_empty() {
                if !extras.is_empty() {
                    extras.push('\n');
                }
                extras.push_str("code probable (Cortex) :");
                for l in code.iter().take(3) {
                    extras.push_str(&format!("\n  {l}"));
                }
            }
        }
    }
    Ok((rep, extras))
}
