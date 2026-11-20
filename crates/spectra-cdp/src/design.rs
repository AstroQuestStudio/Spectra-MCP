//! Revue de design avec profil de style.
//!
//! À partir d'un profil de style (JSON, fourni par l'utilisateur : règles, interdits, chiffres),
//! la page est capturée à plusieurs largeurs, en thème clair ET sombre
//! (`Emulation.setDeviceMetricsOverride` + `Emulation.setEmulatedMedia`, état toujours restauré),
//! une sonde JS (`design_probe.js`) mesure le DOM une fois par condition, puis les règles du profil
//! sont évaluées côté Rust par [`evaluate_rules`] (fonction PURE, testée sans navigateur).
//!
//! Les règles non mesurables (`visual_rules`) ne produisent pas de constat : elles deviennent des
//! `vision_requests`. Si `SPECTRA_VISION_CMD` est définie, la commande reçoit ces demandes sur stdin
//! et renvoie des constats fusionnés (`source: "vision"`). Format et contrat : `docs/DESIGN_REVIEW.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chromiumoxide::page::Page;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// Identifiant de schéma du rapport (stable).
pub const SCHEMA: &str = "spectra.design-review/1";
/// Version maximale du format de profil comprise par ce module.
pub const PROFILE_VERSION: u32 = 1;
const PROBE_JS: &str = include_str!("design_probe.js");
const PROBE_MARKER: &str = "__SPECTRA_CONFIG__";
const MAX_PROBE_ELEMENTS: u32 = 400;
const VISION_TIMEOUT: Duration = Duration::from_secs(120);

// ───────────────────────────── profil ─────────────────────────────

/// Profil de style : donnée pure, jamais exécutée.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct StyleProfile {
    pub version: u32,
    pub name: String,
    pub description: String,
    /// Largeurs par défaut (si `ReviewOpts::widths` est `None`).
    pub widths: Vec<u32>,
    /// Thèmes par défaut : `"light"` / `"dark"`.
    pub themes: Vec<String>,
    pub rules: Vec<Rule>,
    pub visual_rules: Vec<VisualRule>,
}

impl StyleProfile {
    pub fn from_json(text: &str) -> Result<Self> {
        let text = text.trim_start_matches('\u{feff}');
        let mut p: StyleProfile = serde_json::from_str(text).context("profil de style : JSON invalide")?;
        if p.version == 0 {
            p.version = 1;
        }
        if p.version > PROFILE_VERSION {
            bail!(
                "profil de style : version {} non supportée (ce Spectra comprend jusqu'à la version {PROFILE_VERSION})",
                p.version
            );
        }
        let mut seen = BTreeSet::new();
        for (i, r) in p.rules.iter_mut().enumerate() {
            if r.id.trim().is_empty() {
                r.id = format!("{}-{}", r.kind, i + 1);
            }
            if !seen.insert(r.id.clone()) {
                bail!("profil de style : identifiant de règle en double « {} »", r.id);
            }
        }
        Ok(p)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("profil de style : lecture impossible de {}", path.display()))?;
        Self::from_json(&text).with_context(|| format!("profil {}", path.display()))
    }
}

/// Règle mesurable. Les paramètres propres à chaque type sont dans `params` (voir DESIGN_REVIEW.md).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Rule {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub severity: String,
    pub message: String,
    pub enabled: bool,
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

impl Default for Rule {
    fn default() -> Self {
        Rule { id: String::new(), kind: String::new(), severity: "majeur".into(), message: String::new(), enabled: true, params: Map::new() }
    }
}

impl Rule {
    fn num(&self, k: &str, d: f64) -> f64 {
        self.params.get(k).and_then(Value::as_f64).unwrap_or(d)
    }
    fn opt_num(&self, k: &str) -> Option<f64> {
        self.params.get(k).and_then(Value::as_f64)
    }
    fn flag(&self, k: &str, d: bool) -> bool {
        self.params.get(k).and_then(Value::as_bool).unwrap_or(d)
    }
    fn strs(&self, k: &str) -> Vec<String> {
        match self.params.get(k) {
            Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            Some(Value::String(s)) => vec![s.clone()],
            _ => vec![],
        }
    }
    fn nums(&self, k: &str) -> Vec<f64> {
        match self.params.get(k) {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_f64).collect(),
            Some(v) => v.as_f64().into_iter().collect(),
            None => vec![],
        }
    }
    fn sev(&self) -> &'static str {
        norm_severity(&self.severity)
    }
    /// La règle s'applique-t-elle à cette condition ? (`widths`, `min_width`, `max_width`, `themes`)
    fn applies(&self, width: u32, theme: &str) -> bool {
        let ws: Vec<u32> = self.nums("widths").iter().map(|w| *w as u32).collect();
        if !ws.is_empty() && !ws.contains(&width) {
            return false;
        }
        if let Some(m) = self.opt_num("min_width") {
            if (width as f64) < m {
                return false;
            }
        }
        if let Some(m) = self.opt_num("max_width") {
            if (width as f64) > m {
                return false;
            }
        }
        let ts = self.strs("themes");
        if !ts.is_empty() && !ts.iter().any(|t| norm_theme(t).map(|n| n == theme).unwrap_or(false)) {
            return false;
        }
        true
    }
    fn excluded(&self, sel: &str, tag: &str) -> bool {
        self.strs("exclude_tags").iter().any(|t| t.eq_ignore_ascii_case(tag))
            || self.strs("exclude_selectors").iter().any(|s| !s.is_empty() && sel.contains(s.as_str()))
    }
}

/// Règle de jugement visuel : texte libre (chaîne ou objet `{id, text, question, severity, widths, themes}`).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct VisualRule {
    pub id: String,
    pub text: String,
    pub question: String,
    pub severity: String,
    pub widths: Vec<u32>,
    pub themes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum VisualRaw {
    Text(String),
    Full(VisualFull),
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct VisualFull {
    id: String,
    text: String,
    rule: String,
    question: String,
    severity: String,
    widths: Vec<u32>,
    themes: Vec<String>,
}
impl<'de> Deserialize<'de> for VisualRule {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(match VisualRaw::deserialize(d)? {
            VisualRaw::Text(t) => VisualRule { text: t, ..Default::default() },
            VisualRaw::Full(f) => VisualRule {
                id: f.id,
                text: if f.text.is_empty() { f.rule } else { f.text },
                question: f.question,
                severity: f.severity,
                widths: f.widths,
                themes: f.themes,
            },
        })
    }
}

// ───────────────────────────── options & rapport ─────────────────────────────

#[derive(Debug, Clone)]
pub struct ReviewOpts {
    pub out_dir: PathBuf,
    pub widths: Option<Vec<u32>>,
    /// `"light"` / `"dark"` (alias `clair` / `sombre`).
    pub themes: Option<Vec<String>>,
    pub save_screenshots: bool,
    pub max_findings: usize,
}

impl Default for ReviewOpts {
    fn default() -> Self {
        ReviewOpts { out_dir: PathBuf::from("design-review"), widths: None, themes: None, save_screenshots: true, max_findings: 60 }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ElementRef {
    pub selector: String,
    pub tag: String,
    /// ≤ 60 caractères.
    pub text: String,
    pub rect: Rect,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FindingCondition {
    /// Première largeur concernée (la plus petite).
    pub width: u32,
    /// Premier thème concerné.
    pub theme: String,
    /// Toutes les largeurs où le constat apparaît (dédoublonnage).
    pub widths: Vec<u32>,
    pub themes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Finding {
    pub id: String,
    pub rule: String,
    /// `bloquant` | `majeur` | `mineur` | `info`
    pub severity: String,
    pub message: String,
    pub element: ElementRef,
    pub condition: FindingCondition,
    pub measured: Value,
    pub expected: Value,
    /// `probe` (mesure) ou `vision` (commande `SPECTRA_VISION_CMD`).
    pub source: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProfileInfo {
    pub name: String,
    pub version: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ConditionInfo {
    pub width: u32,
    pub height: u32,
    pub theme: String,
    pub screenshot: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Counts {
    pub bloquant: usize,
    pub majeur: usize,
    pub mineur: usize,
    pub info: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Summary {
    pub counts: Counts,
    /// Nombre total de constats avant la borne `max_findings`.
    pub total: usize,
    /// Constats retirés du rapport par la borne `max_findings`.
    pub omitted: usize,
    /// `true` s'il n'y a ni constat bloquant ni constat majeur.
    pub passed: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct VisionRequest {
    pub rule: String,
    pub question: String,
    pub severity: String,
    pub screenshots: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Review {
    pub schema: String,
    pub url: String,
    pub profile: ProfileInfo,
    pub conditions: Vec<ConditionInfo>,
    pub findings: Vec<Finding>,
    pub summary: Summary,
    pub vision_requests: Vec<VisionRequest>,
    /// Avertissements d'exécution (shadow DOM non couvert, sonde tronquée, commande vision en échec…).
    pub notes: Vec<String>,
}

// ───────────────────────────── résultat de sonde ─────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeElement {
    pub sel: String,
    pub tag: String,
    pub text: String,
    pub rect: Rect,
    pub interactive: bool,
    pub disabled: bool,
    /// `display: inline` (lien dans une phrase : exempté de la taille de cible).
    pub inline: bool,
    pub has_text: bool,
    pub fixed: bool,
    /// Dépasse le bord droit du viewport sans être rogné par un ancêtre.
    pub off: bool,
    /// Couleur du texte `[r,g,b,a]`.
    pub color: Option<[f64; 4]>,
    /// Fond EFFECTIF `[r,g,b]` (ancêtres composés, alpha géré).
    pub bg: Option<[f64; 3]>,
    /// Image/dégradé/flou de fond dans la chaîne : le fond effectif n'est pas fiable.
    pub bg_uncertain: bool,
    pub bg_own: Option<[f64; 4]>,
    pub border_color: Option<[f64; 4]>,
    pub opacity: f64,
    pub font_size: f64,
    pub font_weight: f64,
    /// Première famille de `font-family`, en minuscules, sans guillemets.
    pub font_family: String,
    /// Longueur de ligne estimée en caractères (blocs de texte ≥ 60 car.).
    pub cpl: Option<u32>,
    pub sw: f64,
    pub cw: f64,
    pub overflow_x: String,
    pub text_overflow: String,
    pub pad: [f64; 4],
    pub mar: [f64; 4],
    pub gap: [f64; 2],
    pub radius: f64,
    pub pill: bool,
    pub shadows: Vec<Shadow>,
    pub text_shadow: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Shadow {
    pub x: f64,
    pub y: f64,
    pub blur: f64,
    pub spread: f64,
    pub inset: bool,
    pub alpha: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PageMetrics {
    pub scroll_w: f64,
    pub client_w: f64,
    pub scroll_h: f64,
    pub client_h: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Band {
    pub screen: u32,
    pub interactive: u32,
    pub text_blocks: u32,
}

/// Occurrence d'une règle `forbid_css`, `forbid_selector` ou `forbid_text_regex` relevée par la sonde.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeHit {
    pub rule: String,
    pub idx: usize,
    pub property: String,
    pub value: String,
    pub matched: String,
    pub count: u32,
    pub sel: String,
    pub tag: String,
    pub text: String,
    pub rect: Rect,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportantInfo {
    pub inline: u32,
    pub sheets: u32,
    pub scanned_rules: u32,
    pub samples: Vec<String>,
}

/// Mesures d'UNE condition (largeur × thème). Désérialisé de la sortie de `design_probe.js`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeResult {
    pub width: u32,
    pub height: u32,
    /// `"light"` ou `"dark"` (thème demandé).
    pub theme: String,
    pub url: String,
    pub inner_w: f64,
    pub inner_h: f64,
    /// Thème réellement observé par `matchMedia` (contrôle de l'émulation).
    pub scheme: String,
    pub page: PageMetrics,
    pub elements: Vec<ProbeElement>,
    pub total_elements: u32,
    pub truncated: bool,
    pub shadow_roots: u32,
    pub iframes: u32,
    /// Famille principale → nombre d'éléments texte (tous, pas seulement les retenus).
    pub families: BTreeMap<String, u32>,
    pub font_sizes: BTreeMap<String, u32>,
    pub bands: Vec<Band>,
    pub css_hits: Vec<ProbeHit>,
    pub selector_hits: Vec<ProbeHit>,
    pub text_hits: Vec<ProbeHit>,
    pub important: ImportantInfo,
    pub notes: Vec<String>,
}

// ───────────────────────────── utilitaires ─────────────────────────────

fn norm_severity(s: &str) -> &'static str {
    match s.trim().to_lowercase().as_str() {
        "bloquant" | "blocker" | "blocking" | "critical" | "critique" => "bloquant",
        "majeur" | "major" | "error" => "majeur",
        "mineur" | "minor" | "warning" | "warn" => "mineur",
        "info" | "note" | "hint" => "info",
        _ => "majeur",
    }
}

fn sev_rank(s: &str) -> u8 {
    match s {
        "bloquant" => 0,
        "majeur" => 1,
        "mineur" => 2,
        _ => 3,
    }
}

fn norm_theme(t: &str) -> Option<&'static str> {
    match t.trim().to_lowercase().as_str() {
        "light" | "clair" => Some("light"),
        "dark" | "sombre" => Some("dark"),
        _ => None,
    }
}

fn trunc(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= n {
        s
    } else {
        let mut o: String = s.chars().take(n.saturating_sub(1)).collect();
        o.push('…');
        o
    }
}

fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Luminance relative WCAG 2.x (sRGB, composantes 0..255).
pub fn relative_luminance(rgb: [f64; 3]) -> f64 {
    let lin = |c: f64| {
        let c = (c / 255.0).clamp(0.0, 1.0);
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

/// Rapport de contraste WCAG (1..21), indépendant de l'ordre des deux couleurs.
pub fn contrast_ratio(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn parse_hex(s: &str) -> Option<[f64; 3]> {
    let h = s.trim().trim_start_matches('#');
    let v = |i: usize, n: usize| u8::from_str_radix(h.get(i..i + n)?, 16).ok();
    match h.len() {
        3 => {
            let c = |i| v(i, 1).map(|x| (x * 17) as f64);
            Some([c(0)?, c(1)?, c(2)?])
        }
        6 | 8 => Some([v(0, 2)? as f64, v(2, 2)? as f64, v(4, 2)? as f64]),
        _ => None,
    }
}

fn to_hex(c: [f64; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0].round() as u8, c[1].round() as u8, c[2].round() as u8)
}

fn rgb_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Teinte (0..360), saturation et luminosité HSL (0..1).
fn rgb_to_hsl(c: [f64; 3]) -> (f64, f64, f64) {
    let (r, g, b) = (c[0] / 255.0, c[1] / 255.0, c[2] / 255.0);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let l = (mx + mn) / 2.0;
    let d = mx - mn;
    if d < 1e-9 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if mx == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if mx == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn eref(e: &ProbeElement) -> ElementRef {
    ElementRef { selector: e.sel.clone(), tag: e.tag.clone(), text: trunc(&e.text, 60), rect: e.rect.clone() }
}

fn page_ref(p: &ProbeResult) -> ElementRef {
    ElementRef { selector: "html".into(), tag: "html".into(), text: String::new(), rect: Rect { x: 0.0, y: 0.0, w: p.page.client_w, h: p.page.client_h } }
}

fn hit_ref(h: &ProbeHit) -> ElementRef {
    ElementRef { selector: h.sel.clone(), tag: h.tag.clone(), text: trunc(&h.text, 60), rect: h.rect.clone() }
}

// ───────────────────────────── évaluation des règles ─────────────────────────────

struct Raw {
    key: String,
    finding: Finding,
}

struct Ctx<'a> {
    rule: &'a Rule,
    p: &'a ProbeResult,
    out: &'a mut Vec<Raw>,
}

impl Ctx<'_> {
    fn push(&mut self, sub: &str, element: ElementRef, detail: String, measured: Value, expected: Value) {
        let key = format!("{}|{}|{}", self.rule.id, sub, element.selector);
        let message = if self.rule.message.is_empty() { detail } else { format!("{} ({})", self.rule.message, detail) };
        self.out.push(Raw {
            finding: Finding {
                id: format!("{}-{:08x}", self.rule.id, fnv1a(&key)),
                rule: self.rule.id.clone(),
                severity: self.rule.sev().into(),
                message,
                element,
                condition: FindingCondition {
                    width: self.p.width,
                    theme: self.p.theme.clone(),
                    widths: vec![self.p.width],
                    themes: vec![self.p.theme.clone()],
                },
                measured,
                expected,
                source: "probe".into(),
            },
            key,
        });
    }
}

/// Évalue les règles mesurables du profil sur les mesures déjà prises. PUR : aucun accès navigateur.
/// Les constats identiques sur le même élément à plusieurs largeurs/thèmes sont fusionnés en une ligne.
pub fn evaluate_rules(profile: &StyleProfile, probes: &[ProbeResult]) -> Vec<Finding> {
    let mut raws: Vec<Raw> = Vec::new();
    for p in probes {
        for rule in &profile.rules {
            if !rule.enabled || !rule.applies(p.width, &p.theme) {
                continue;
            }
            let mut cx = Ctx { rule, p, out: &mut raws };
            match rule.kind.as_str() {
                "contrast" => eval_contrast(&mut cx),
                "overflow" => eval_overflow(&mut cx),
                "touch_target" => eval_touch(&mut cx),
                "density" => eval_density(&mut cx),
                "spacing_scale" => eval_spacing(&mut cx),
                "palette" => eval_palette(&mut cx),
                "typography" => eval_typography(&mut cx),
                "radius_shadow" => eval_radius_shadow(&mut cx),
                "forbid_css" | "forbid_selector" | "forbid_text_regex" => eval_hits(&mut cx),
                "forbid_important" => eval_important(&mut cx),
                other => {
                    let el = page_ref(p);
                    cx.push("unknown", el, format!("type de règle inconnu « {other} » (règle ignorée)"), json!(other), Value::Null);
                    if let Some(last) = cx.out.last_mut() {
                        last.finding.severity = "info".into();
                    }
                }
            }
        }
    }
    finalize(profile, raws)
}

fn finalize(profile: &StyleProfile, raws: Vec<Raw>) -> Vec<Finding> {
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut merged: Vec<Finding> = Vec::new();
    for r in raws {
        match index.get(&r.key) {
            Some(&i) => {
                let f = &mut merged[i];
                for w in &r.finding.condition.widths {
                    if !f.condition.widths.contains(w) {
                        f.condition.widths.push(*w);
                    }
                }
                for t in &r.finding.condition.themes {
                    if !f.condition.themes.contains(t) {
                        f.condition.themes.push(t.clone());
                    }
                }
            }
            None => {
                index.insert(r.key, merged.len());
                merged.push(r.finding);
            }
        }
    }
    for f in &mut merged {
        f.condition.widths.sort_unstable();
        f.condition.themes.sort();
        f.condition.width = f.condition.widths.first().copied().unwrap_or(0);
        f.condition.theme = f.condition.themes.first().cloned().unwrap_or_default();
    }
    merged.sort_by(|a, b| {
        sev_rank(&a.severity)
            .cmp(&sev_rank(&b.severity))
            .then_with(|| a.rule.cmp(&b.rule))
            .then_with(|| a.element.rect.y.partial_cmp(&b.element.rect.y).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.element.selector.cmp(&b.element.selector))
    });
    // plafond par règle (`max_per_rule`, 25 par défaut) : une règle bruyante ne noie pas les autres
    let caps: HashMap<&str, usize> = profile.rules.iter().map(|r| (r.id.as_str(), r.num("max_per_rule", 25.0).max(1.0) as usize)).collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut dropped: BTreeMap<String, (usize, &'static str)> = BTreeMap::new();
    let mut kept = Vec::with_capacity(merged.len());
    for f in merged {
        let cap = caps.get(f.rule.as_str()).copied().unwrap_or(25);
        let n = seen.entry(f.rule.clone()).or_insert(0);
        *n += 1;
        if *n <= cap {
            kept.push(f);
        } else {
            let sev = if f.severity == "bloquant" { "bloquant" } else if f.severity == "majeur" { "majeur" } else if f.severity == "mineur" { "mineur" } else { "info" };
            let e = dropped.entry(f.rule.clone()).or_insert((0, sev));
            e.0 += 1;
        }
    }
    for (rule, (n, _)) in dropped {
        kept.push(Finding {
            id: format!("{rule}-omis"),
            rule: rule.clone(),
            severity: "info".into(),
            message: format!("{n} autre(s) constat(s) de la règle « {rule} » omis (plafond max_per_rule)"),
            element: ElementRef { selector: "html".into(), tag: "html".into(), ..Default::default() },
            condition: FindingCondition::default(),
            measured: json!(n),
            expected: Value::Null,
            source: "probe".into(),
        });
    }
    kept
}

fn eval_contrast(cx: &mut Ctx) {
    let min = cx.rule.num("min_ratio", 4.5);
    let large_min = cx.rule.num("large_min_ratio", 3.0);
    let large_px = cx.rule.num("large_px", 24.0);
    let bold_large_px = cx.rule.num("large_bold_px", 18.66);
    let include_uncertain = cx.rule.flag("include_uncertain", false);
    let ignore_disabled = cx.rule.flag("ignore_disabled", true);
    let p = cx.p;
    for e in &p.elements {
        if !e.has_text || (e.disabled && ignore_disabled) || cx.rule.excluded(&e.sel, &e.tag) {
            continue;
        }
        let (Some(c), Some(bg)) = (e.color, e.bg) else { continue };
        if e.bg_uncertain && !include_uncertain {
            continue;
        }
        let a = (c[3] * if e.opacity > 0.0 { e.opacity } else { 1.0 }).clamp(0.0, 1.0);
        let fg = [c[0] * a + bg[0] * (1.0 - a), c[1] * a + bg[1] * (1.0 - a), c[2] * a + bg[2] * (1.0 - a)];
        let ratio = contrast_ratio(fg, bg);
        let large = e.font_size >= large_px || (e.font_size >= bold_large_px && e.font_weight >= 700.0);
        let need = if large { large_min } else { min };
        if ratio + 1e-9 < need {
            cx.push(
                "contrast",
                eref(e),
                format!("contraste {:.2}:1 < {:.1}:1 requis (texte {} sur fond {}, {}px{})", ratio, need, to_hex(fg), to_hex(bg), r1(e.font_size), if large { ", grand texte" } else { "" }),
                json!(r2(ratio)),
                json!(need),
            );
        }
    }
}

fn eval_overflow(cx: &mut Ctx) {
    let tol = cx.rule.num("tolerance_px", 1.0);
    let checks = {
        let c = cx.rule.strs("check");
        if c.is_empty() { vec!["page".to_string(), "culprits".into(), "spill".into(), "clipped".into()] } else { c }
    };
    let has = |k: &str| checks.iter().any(|c| c == k);
    let p = cx.p;
    let page_overflows = p.page.client_w > 0.0 && p.page.scroll_w > p.page.client_w + tol;
    if page_overflows && has("page") {
        cx.push(
            "page",
            page_ref(p),
            format!("la page défile horizontalement : largeur de contenu {}px pour {}px visibles", p.page.scroll_w.round(), p.page.client_w.round()),
            json!(p.page.scroll_w.round()),
            json!(p.page.client_w.round()),
        );
    }
    for e in &p.elements {
        if cx.rule.excluded(&e.sel, &e.tag) {
            continue;
        }
        if page_overflows && has("culprits") && e.off && !e.fixed {
            let right = (e.rect.x + e.rect.w).round();
            cx.push(
                "culprit",
                eref(e),
                format!("dépasse le bord droit du viewport (bord à {right}px pour {}px)", p.page.client_w.round()),
                json!(right),
                json!(p.page.client_w.round()),
            );
        }
        if e.inline || e.cw <= 0.0 || e.sw <= e.cw + tol {
            continue;
        }
        if has("spill") && e.overflow_x == "visible" {
            cx.push(
                "spill",
                eref(e),
                format!("le contenu déborde de sa boîte ({}px pour {}px)", e.sw.round(), e.cw.round()),
                json!(e.sw.round()),
                json!(e.cw.round()),
            );
        } else if has("clipped") && matches!(e.overflow_x.as_str(), "hidden" | "clip") && e.text_overflow != "ellipsis" && e.has_text {
            cx.push(
                "clipped",
                eref(e),
                format!("contenu rogné sans ellipse ({}px dans {}px)", e.sw.round(), e.cw.round()),
                json!(e.sw.round()),
                json!(e.cw.round()),
            );
        }
    }
}

fn rect_gap(a: &Rect, b: &Rect) -> Option<f64> {
    // None si l'un contient l'autre (cibles imbriquées) ; 0 si chevauchement partiel ou contact
    let contains = |o: &Rect, i: &Rect| i.x >= o.x - 0.5 && i.y >= o.y - 0.5 && i.x + i.w <= o.x + o.w + 0.5 && i.y + i.h <= o.y + o.h + 0.5;
    if contains(a, b) || contains(b, a) {
        return None;
    }
    let dx = (a.x.max(b.x) - (a.x + a.w).min(b.x + b.w)).max(0.0);
    let dy = (a.y.max(b.y) - (a.y + a.h).min(b.y + b.h)).max(0.0);
    Some((dx * dx + dy * dy).sqrt())
}

fn eval_touch(cx: &mut Ctx) {
    let min = cx.rule.num("min_size", 44.0);
    let min_gap = cx.rule.num("min_gap", 8.0);
    let exempt = cx.rule.num("gap_exempt_size", min);
    let ignore_inline = cx.rule.flag("ignore_inline", true);
    let ignore_disabled = cx.rule.flag("ignore_disabled", true);
    if let Some(m) = cx.rule.opt_num("max_viewport_width") {
        if (cx.p.width as f64) > m {
            return;
        }
    }
    let p = cx.p;
    let targets: Vec<&ProbeElement> = p
        .elements
        .iter()
        .filter(|e| e.interactive && !(e.disabled && ignore_disabled) && !(e.inline && ignore_inline) && !cx.rule.excluded(&e.sel, &e.tag))
        .collect();
    for e in &targets {
        if e.rect.w + 0.5 < min || e.rect.h + 0.5 < min {
            cx.push(
                "size",
                eref(e),
                format!("cible tactile {}×{}px < {}×{}px", e.rect.w.round(), e.rect.h.round(), min, min),
                json!(format!("{}x{}", e.rect.w.round(), e.rect.h.round())),
                json!(format!("{}x{}", min, min)),
            );
        }
    }
    if min_gap > 0.0 {
        let mut reported: BTreeSet<&str> = BTreeSet::new();
        for (i, a) in targets.iter().enumerate() {
            for b in targets.iter().skip(i + 1) {
                if (a.rect.y - b.rect.y).abs() > 400.0 {
                    continue;
                }
                if a.rect.w >= exempt && a.rect.h >= exempt && b.rect.w >= exempt && b.rect.h >= exempt {
                    continue;
                }
                let Some(g) = rect_gap(&a.rect, &b.rect) else { continue };
                if g + 0.5 < min_gap && reported.insert(a.sel.as_str()) {
                    cx.push(
                        "gap",
                        eref(a),
                        format!("écart de {}px avec « {} » < {}px entre cibles", r1(g), trunc(if b.text.is_empty() { &b.sel } else { &b.text }, 30), min_gap),
                        json!(r1(g)),
                        json!(min_gap),
                    );
                }
            }
        }
    }
}

fn eval_density(cx: &mut Ctx) {
    let p = cx.p;
    if let Some(min_font) = cx.rule.opt_num("min_font_px") {
        for e in p.elements.iter().filter(|e| e.has_text && e.font_size > 0.0 && e.font_size + 0.01 < min_font && !cx.rule.excluded(&e.sel, &e.tag)) {
            cx.push("min_font", eref(e), format!("taille de police {}px < {}px", r1(e.font_size), min_font), json!(r1(e.font_size)), json!(min_font));
        }
    }
    if let Some(max_cpl) = cx.rule.opt_num("max_line_chars") {
        for e in p.elements.iter().filter(|e| e.cpl.map(|c| c as f64 > max_cpl).unwrap_or(false) && !cx.rule.excluded(&e.sel, &e.tag)) {
            let c = e.cpl.unwrap_or(0);
            cx.push("line_chars", eref(e), format!("longueur de ligne ≈ {c} caractères > {max_cpl}"), json!(c), json!(max_cpl));
        }
    }
    if let Some(max_i) = cx.rule.opt_num("max_interactive_per_screen") {
        if let Some(b) = p.bands.iter().max_by_key(|b| b.interactive) {
            if b.interactive as f64 > max_i {
                cx.push("interactive", page_ref(p), format!("{} éléments interactifs sur l'écran n°{} > {}", b.interactive, b.screen + 1, max_i), json!(b.interactive), json!(max_i));
            }
        }
    }
    if let Some(max_t) = cx.rule.opt_num("max_text_blocks_per_screen") {
        if let Some(b) = p.bands.iter().max_by_key(|b| b.text_blocks) {
            if b.text_blocks as f64 > max_t {
                cx.push("text_blocks", page_ref(p), format!("{} blocs de texte sur l'écran n°{} > {}", b.text_blocks, b.screen + 1, max_t), json!(b.text_blocks), json!(max_t));
            }
        }
    }
}

fn eval_spacing(cx: &mut Ctx) {
    let step = cx.rule.num("step", 4.0);
    if step <= 0.0 {
        return;
    }
    let tol = cx.rule.num("tolerance", 0.5);
    let allow = cx.rule.nums("allow");
    let props = {
        let s = cx.rule.strs("properties");
        if s.is_empty() { vec!["padding".to_string(), "margin".into(), "gap".into()] } else { s }
    };
    let on = |k: &str| props.iter().any(|p| p == k);
    let off_scale = |v: f64| -> bool {
        if v < 1.0 || allow.iter().any(|a| (a - v).abs() <= tol) {
            return false;
        }
        let r = v % step;
        r.min(step - r) > tol
    };
    let sides = ["haut", "droite", "bas", "gauche"];
    let p = cx.p;
    for e in &p.elements {
        if cx.rule.excluded(&e.sel, &e.tag) {
            continue;
        }
        let mut bad: Vec<String> = Vec::new();
        if on("padding") {
            for (i, v) in e.pad.iter().enumerate() {
                if off_scale(*v) {
                    bad.push(format!("padding-{} {}px", sides[i], r1(*v)));
                }
            }
        }
        if on("margin") || on("margin-block") {
            for i in [0usize, 2] {
                if off_scale(e.mar[i]) {
                    bad.push(format!("margin-{} {}px", sides[i], r1(e.mar[i])));
                }
            }
        }
        if on("margin-inline") {
            for i in [1usize, 3] {
                if off_scale(e.mar[i]) {
                    bad.push(format!("margin-{} {}px", sides[i], r1(e.mar[i])));
                }
            }
        }
        if on("gap") {
            for (i, v) in e.gap.iter().enumerate() {
                if off_scale(*v) {
                    bad.push(format!("{} {}px", if i == 0 { "row-gap" } else { "column-gap" }, r1(*v)));
                }
            }
        }
        if !bad.is_empty() {
            cx.push("spacing", eref(e), format!("espacement hors échelle de {step}px : {}", bad.join(", ")), json!(bad.join(", ")), json!(format!("multiple de {step}px")));
        }
    }
}

fn eval_palette(cx: &mut Ctx) {
    let allowed: Vec<[f64; 3]> = cx.rule.strs("allowed").iter().filter_map(|s| parse_hex(s)).collect();
    let forbidden: Vec<[f64; 3]> = cx.rule.strs("forbidden").iter().filter_map(|s| parse_hex(s)).collect();
    let tol = cx.rule.num("tolerance", 12.0);
    let ftol = cx.rule.num("forbidden_tolerance", 6.0);
    let ignore_neutral = cx.rule.flag("ignore_neutral", true);
    let props = {
        let s = cx.rule.strs("properties");
        if s.is_empty() { vec!["color".to_string(), "background".into(), "border".into()] } else { s }
    };
    let hues: Vec<(String, f64, f64, f64, f64, f64)> = match cx.rule.params.get("forbidden_hues") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|h| {
                let g = |k: &str, d: f64| h.get(k).and_then(Value::as_f64).unwrap_or(d);
                (h.get("name").and_then(Value::as_str).unwrap_or("teinte interdite").to_string(), g("from", 0.0), g("to", 360.0), g("min_saturation", 0.25), g("min_lightness", 0.08), g("max_lightness", 0.95))
            })
            .collect(),
        _ => vec![],
    };
    let p = cx.p;
    for e in &p.elements {
        if cx.rule.excluded(&e.sel, &e.tag) {
            continue;
        }
        let mut samples: Vec<(&str, [f64; 3])> = Vec::new();
        let ok = |c: &[f64; 4]| c[3] >= 0.05;
        if props.iter().any(|x| x == "color") && e.has_text {
            if let Some(c) = e.color.filter(ok) {
                samples.push(("couleur du texte", [c[0], c[1], c[2]]));
            }
        }
        if props.iter().any(|x| x == "background") {
            if let Some(c) = e.bg_own.filter(ok) {
                samples.push(("fond", [c[0], c[1], c[2]]));
            }
        }
        if props.iter().any(|x| x == "border") {
            if let Some(c) = e.border_color.filter(ok) {
                samples.push(("bordure", [c[0], c[1], c[2]]));
            }
        }
        for (what, c) in samples {
            let hex = to_hex(c);
            if let Some(f) = forbidden.iter().find(|f| rgb_dist(**f, c) <= ftol) {
                cx.push(&format!("forbidden:{what}:{hex}"), eref(e), format!("{what} {hex} interdit par le profil ({})", to_hex(*f)), json!(hex), json!("hors liste interdite"));
                continue;
            }
            let (h, s, l) = rgb_to_hsl(c);
            let mut hue_hit = false;
            for (name, from, to, min_s, min_l, max_l) in &hues {
                let inside = if from <= to { h >= *from && h <= *to } else { h >= *from || h <= *to };
                if inside && s >= *min_s && l >= *min_l && l <= *max_l {
                    cx.push(&format!("hue:{what}:{hex}"), eref(e), format!("{what} {hex} : teinte interdite « {name} » ({}°, saturation {:.2})", h.round(), s), json!(hex), json!(format!("hors {name}")));
                    hue_hit = true;
                    break;
                }
            }
            if hue_hit || allowed.is_empty() {
                continue;
            }
            let neutral = c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]) <= 10.0;
            if ignore_neutral && neutral {
                continue;
            }
            if !allowed.iter().any(|a| rgb_dist(*a, c) <= tol) {
                cx.push(&format!("outside:{what}:{hex}"), eref(e), format!("{what} {hex} hors palette"), json!(hex), json!("couleur de la palette"));
            }
        }
    }
}

fn eval_typography(cx: &mut Ctx) {
    let p = cx.p;
    let allowed: Vec<String> = cx.rule.strs("allowed_families").iter().map(|s| s.trim().to_lowercase()).collect();
    let max_fam = cx.rule.opt_num("max_families");
    let sizes = cx.rule.nums("allowed_sizes");
    let stol = cx.rule.num("size_tolerance", 0.5);
    if !allowed.is_empty() {
        for (fam, n) in &p.families {
            if fam.is_empty() || allowed.contains(fam) {
                continue;
            }
            let ex = p.elements.iter().find(|e| &e.font_family == fam && e.has_text);
            let el = ex.map(eref).unwrap_or_else(|| page_ref(p));
            let mut el = el;
            // clé stable : la famille, pas l'exemple (l'exemple peut varier selon la largeur)
            el.selector = if ex.is_some() { el.selector } else { format!("html font-family:{fam}") };
            cx.push(&format!("family:{fam}"), el, format!("famille « {fam} » hors liste ({n} éléments)"), json!(fam), json!(allowed));
        }
    }
    if let Some(mx) = max_fam {
        let n = p.families.keys().filter(|k| !k.is_empty()).count();
        if n as f64 > mx {
            cx.push("max_families", page_ref(p), format!("{n} familles de police > {mx} ({})", p.families.keys().cloned().collect::<Vec<_>>().join(", ")), json!(n), json!(mx));
        }
    }
    if !sizes.is_empty() {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for e in p.elements.iter().filter(|e| e.has_text && e.font_size > 0.0 && !cx.rule.excluded(&e.sel, &e.tag)) {
            if sizes.iter().any(|s| (s - e.font_size).abs() <= stol) {
                continue;
            }
            let k = format!("{}", r1(e.font_size));
            if !seen.insert(k.clone()) {
                continue;
            }
            let n = p.elements.iter().filter(|o| o.has_text && (o.font_size - e.font_size).abs() < 0.05).count();
            let mut el = eref(e);
            el.selector = e.sel.clone();
            cx.push(&format!("size:{k}"), el, format!("taille {}px hors échelle autorisée ({n} éléments)", r1(e.font_size)), json!(r1(e.font_size)), json!(sizes));
        }
    }
}

fn eval_radius_shadow(cx: &mut Ctx) {
    let max_r = cx.rule.opt_num("max_radius");
    let allowed_r = cx.rule.nums("allowed_radii");
    let allow_pill = cx.rule.flag("allow_pill", true);
    let forbid_shadow = cx.rule.flag("forbid_shadow", false);
    let max_blur = cx.rule.opt_num("max_blur");
    let max_spread = cx.rule.opt_num("max_spread");
    let max_alpha = cx.rule.opt_num("max_alpha");
    let max_layers = cx.rule.opt_num("max_layers");
    let forbid_inset = cx.rule.flag("forbid_inset", false);
    let forbid_glow = cx.rule.flag("forbid_glow", false);
    let glow_min_blur = cx.rule.num("glow_min_blur", 8.0);
    let forbid_text_shadow = cx.rule.flag("forbid_text_shadow", false);
    let rtol = cx.rule.num("radius_tolerance", 0.5);
    let p = cx.p;
    for e in &p.elements {
        if cx.rule.excluded(&e.sel, &e.tag) {
            continue;
        }
        if e.radius > 0.0 && !(e.pill && allow_pill) {
            if let Some(m) = max_r {
                if e.radius > m + rtol {
                    cx.push("radius_max", eref(e), format!("rayon de bord {}px > {}px", r1(e.radius), m), json!(r1(e.radius)), json!(m));
                    continue;
                }
            }
            if !allowed_r.is_empty() && !allowed_r.iter().any(|a| (a - e.radius).abs() <= rtol) {
                cx.push("radius_set", eref(e), format!("rayon de bord {}px hors valeurs autorisées", r1(e.radius)), json!(r1(e.radius)), json!(allowed_r));
                continue;
            }
        }
        let outer: Vec<&Shadow> = e.shadows.iter().collect();
        if !outer.is_empty() && forbid_shadow {
            cx.push("shadow_forbidden", eref(e), "ombre portée interdite par le profil".into(), json!(outer.len()), json!(0));
            continue;
        }
        if let Some(m) = max_layers {
            if outer.len() as f64 > m {
                cx.push("shadow_layers", eref(e), format!("{} couches d'ombre > {}", outer.len(), m), json!(outer.len()), json!(m));
            }
        }
        for s in outer {
            if let Some(m) = max_blur {
                if s.blur > m + 0.01 {
                    cx.push("shadow_blur", eref(e), format!("flou d'ombre {}px > {}px", r1(s.blur), m), json!(r1(s.blur)), json!(m));
                    break;
                }
            }
            if let Some(m) = max_spread {
                if s.spread > m + 0.01 {
                    cx.push("shadow_spread", eref(e), format!("étalement d'ombre {}px > {}px", r1(s.spread), m), json!(r1(s.spread)), json!(m));
                    break;
                }
            }
            if let Some(m) = max_alpha {
                if s.alpha > m + 0.001 {
                    cx.push("shadow_alpha", eref(e), format!("opacité d'ombre {:.2} > {:.2}", s.alpha, m), json!(s.alpha), json!(m));
                    break;
                }
            }
            if forbid_inset && s.inset {
                cx.push("shadow_inset", eref(e), "ombre interne interdite".into(), json!("inset"), json!("aucune"));
                break;
            }
            if forbid_glow && !s.inset && s.x == 0.0 && s.y == 0.0 && s.blur >= glow_min_blur {
                cx.push("shadow_glow", eref(e), format!("halo (ombre sans décalage, flou {}px)", r1(s.blur)), json!(r1(s.blur)), json!(format!("< {glow_min_blur}px ou décalée")));
                break;
            }
        }
        if forbid_text_shadow && e.text_shadow {
            cx.push("text_shadow", eref(e), "text-shadow interdit".into(), json!(true), json!(false));
        }
    }
}

/// Entrées `{property, pattern, message}` d'une règle `forbid_css` (liste `forbid` ou forme à plat).
fn css_entries(rule: &Rule) -> Vec<(String, String, String)> {
    let mut v: Vec<(String, String, String)> = Vec::new();
    let get = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if let Some(Value::Array(a)) = rule.params.get("forbid") {
        for o in a {
            v.push((get(o, "property"), get(o, "pattern"), get(o, "message")));
        }
    }
    if let Some(p) = rule.params.get("property").and_then(Value::as_str) {
        v.push((p.to_string(), rule.params.get("pattern").and_then(Value::as_str).unwrap_or("").to_string(), String::new()));
    }
    v
}

fn selector_entries(rule: &Rule) -> Vec<String> {
    let mut v = rule.strs("selectors");
    v.extend(rule.strs("selector"));
    v
}

fn text_entries(rule: &Rule) -> Vec<String> {
    let mut v = rule.strs("patterns");
    v.extend(rule.strs("pattern"));
    v
}

fn eval_hits(cx: &mut Ctx) {
    let rule = cx.rule;
    let p = cx.p;
    match rule.kind.as_str() {
        "forbid_css" => {
            let entries = css_entries(rule);
            for h in p.css_hits.iter().filter(|h| h.rule == rule.id) {
                let (prop, pat, msg) = entries.get(h.idx).cloned().unwrap_or_default();
                let detail = if msg.is_empty() { format!("propriété interdite {}: {}", h.property, trunc(&h.value, 50)) } else { msg };
                cx.push(&format!("css:{}", h.property), hit_ref(h), detail, json!(trunc(&h.value, 80)), json!(if pat.is_empty() { format!("{prop} absent") } else { format!("ne correspond pas à /{pat}/") }));
            }
        }
        "forbid_selector" => {
            let entries = selector_entries(rule);
            for h in p.selector_hits.iter().filter(|h| h.rule == rule.id) {
                let s = entries.get(h.idx).cloned().unwrap_or_default();
                cx.push(&format!("selector:{s}"), hit_ref(h), format!("élément interdit « {s} » ({} occurrence(s))", h.count), json!(h.count), json!(0));
            }
        }
        _ => {
            let entries = text_entries(rule);
            for h in p.text_hits.iter().filter(|h| h.rule == rule.id) {
                let pat = entries.get(h.idx).cloned().unwrap_or_default();
                cx.push(&format!("text:{pat}"), hit_ref(h), format!("texte interdit « {} » (motif /{pat}/)", trunc(&h.matched, 40)), json!(trunc(&h.matched, 40)), json!("absent"));
            }
        }
    }
}

fn eval_important(cx: &mut Ctx) {
    let max = cx.rule.num("max", 0.0);
    let n = (cx.p.important.inline + cx.p.important.sheets) as f64;
    if n > max {
        cx.push(
            "important",
            page_ref(cx.p),
            format!("{} déclaration(s) !important ({} en ligne, {} règles de feuille) > {}", n, cx.p.important.inline, cx.p.important.sheets, max),
            json!(n),
            json!(max),
        );
    }
}

// ───────────────────────────── configuration de sonde ─────────────────────────────

/// Configuration passée à la sonde : uniquement des chaînes (motifs, sélecteurs, noms de propriétés).
pub fn probe_config(profile: &StyleProfile) -> Value {
    let mut css = vec![];
    let mut sels = vec![];
    let mut texts = vec![];
    let mut important = false;
    for r in profile.rules.iter().filter(|r| r.enabled) {
        match r.kind.as_str() {
            "forbid_css" => {
                for (idx, (prop, pat, _)) in css_entries(r).into_iter().enumerate() {
                    if !prop.is_empty() {
                        css.push(json!({"rule": r.id, "idx": idx, "property": prop, "pattern": pat, "flags": "i"}));
                    }
                }
            }
            "forbid_selector" => {
                for (idx, s) in selector_entries(r).into_iter().enumerate() {
                    sels.push(json!({"rule": r.id, "idx": idx, "selector": s}));
                }
            }
            "forbid_text_regex" => {
                let flags = r.params.get("flags").and_then(Value::as_str).unwrap_or("i").to_string();
                for (idx, s) in text_entries(r).into_iter().enumerate() {
                    texts.push(json!({"rule": r.id, "idx": idx, "pattern": s, "flags": flags}));
                }
            }
            "forbid_important" => important = true,
            _ => {}
        }
    }
    json!({"maxElements": MAX_PROBE_ELEMENTS, "forbidCss": css, "forbidSelectors": sels, "forbidText": texts, "important": important})
}

/// Script de sonde complet (la configuration JSON remplace l'unique marqueur du fichier).
pub fn probe_script(profile: &StyleProfile) -> String {
    let cfg = probe_config(profile).to_string().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
    PROBE_JS.replacen(PROBE_MARKER, &cfg, 1)
}

// ───────────────────────────── vision ─────────────────────────────

fn build_vision_requests(profile: &StyleProfile, shots: &[(u32, String, String)]) -> Vec<VisionRequest> {
    profile
        .visual_rules
        .iter()
        .enumerate()
        .filter(|(_, v)| !v.text.trim().is_empty() || !v.question.trim().is_empty())
        .map(|(i, v)| {
            let themes: Vec<&'static str> = v.themes.iter().filter_map(|t| norm_theme(t)).collect();
            let screenshots: Vec<String> = shots
                .iter()
                .filter(|(w, t, _)| (v.widths.is_empty() || v.widths.contains(w)) && (themes.is_empty() || themes.contains(&t.as_str())))
                .map(|(_, _, path)| path.clone())
                .collect();
            let question = if v.question.trim().is_empty() {
                format!("La page respecte-t-elle cette règle de style : « {} » ? Cite les éléments fautifs (zone de l'écran, texte visible) et propose une correction.", v.text.trim())
            } else {
                v.question.clone()
            };
            VisionRequest {
                rule: if v.id.trim().is_empty() { format!("visual-{}", i + 1) } else { v.id.clone() },
                question,
                severity: if v.severity.trim().is_empty() { "mineur".into() } else { norm_severity(&v.severity).into() },
                screenshots,
            }
        })
        .collect()
}

/// Interprète la sortie JSON d'une commande de vision (`{"findings":[...]}`) : constats normalisés, `source = "vision"`.
pub fn parse_vision_output(stdout: &str, requests: &[VisionRequest]) -> Result<Vec<Finding>> {
    let v: Value = serde_json::from_str(stdout.trim()).context("sortie de la commande de vision : JSON invalide")?;
    let arr = v.get("findings").cloned().unwrap_or_else(|| json!([]));
    let mut list: Vec<Finding> = serde_json::from_value(arr).context("sortie de la commande de vision : « findings » invalide")?;
    for (i, f) in list.iter_mut().enumerate() {
        f.source = "vision".into();
        f.severity = norm_severity(&f.severity).into();
        if f.rule.is_empty() {
            f.rule = requests.first().map(|r| r.rule.clone()).unwrap_or_else(|| "vision".into());
        }
        if f.id.is_empty() {
            f.id = format!("vision-{:08x}", fnv1a(&format!("{}|{}|{}", f.rule, f.message, i)));
        }
        f.element.text = trunc(&f.element.text, 60);
        if f.condition.widths.is_empty() && f.condition.width > 0 {
            f.condition.widths = vec![f.condition.width];
        }
        if f.condition.themes.is_empty() && !f.condition.theme.is_empty() {
            f.condition.themes = vec![f.condition.theme.clone()];
        }
    }
    Ok(list)
}

/// Lance `cmd` via le shell de la plateforme, JSON sur stdin, stdout récupéré ; tué après `timeout`.
fn run_shell_with_timeout(cmd: &str, input: &str, timeout: Duration) -> Result<String> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    let mut c;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c = Command::new("cmd");
        c.arg("/C").raw_arg(cmd);
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    {
        c = Command::new("sh");
        c.arg("-c").arg(cmd);
    }
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().with_context(|| format!("impossible de lancer SPECTRA_VISION_CMD : {cmd}"))?;
    let mut stdin = child.stdin.take();
    let payload = input.to_string();
    std::thread::spawn(move || {
        if let Some(mut s) = stdin.take() {
            let _ = s.write_all(payload.as_bytes());
        }
    });
    let mut out = child.stdout.take().ok_or_else(|| anyhow!("stdout indisponible"))?;
    let mut err = child.stderr.take().ok_or_else(|| anyhow!("stderr indisponible"))?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        let _ = tx.send(s);
    });
    let (etx, erx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        let _ = etx.send(s);
    });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("SPECTRA_VISION_CMD : délai de {} s dépassé (processus arrêté)", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let stdout = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
    let stderr = erx.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
    if !status.success() {
        bail!("SPECTRA_VISION_CMD : code de sortie {:?} ({})", status.code(), trunc(&stderr, 200));
    }
    Ok(stdout)
}

// ───────────────────────────── assemblage ─────────────────────────────

fn count_into(counts: &mut Counts, sev: &str) {
    match sev {
        "bloquant" => counts.bloquant += 1,
        "majeur" => counts.majeur += 1,
        "mineur" => counts.mineur += 1,
        _ => counts.info += 1,
    }
}

/// Résumé + borne `max_findings` (les plus graves d'abord) sur une liste déjà triée.
fn summarize(mut findings: Vec<Finding>, max_findings: usize) -> (Vec<Finding>, Summary) {
    findings.sort_by(|a, b| sev_rank(&a.severity).cmp(&sev_rank(&b.severity)).then_with(|| a.rule.cmp(&b.rule)));
    let mut counts = Counts::default();
    for f in &findings {
        count_into(&mut counts, &f.severity);
    }
    let total = findings.len();
    let max = if max_findings == 0 { usize::MAX } else { max_findings };
    let omitted = total.saturating_sub(max);
    findings.truncate(max);
    let passed = counts.bloquant == 0 && counts.majeur == 0;
    (findings, Summary { counts, total, omitted, passed })
}

/// Construit le rapport à partir des mesures (pur : sans navigateur, sans commande externe).
pub fn assemble_review(
    profile: &StyleProfile,
    probes: &[ProbeResult],
    conditions: Vec<ConditionInfo>,
    extra_findings: Vec<Finding>,
    vision_requests: Vec<VisionRequest>,
    mut notes: Vec<String>,
    max_findings: usize,
) -> Review {
    let mut findings = evaluate_rules(profile, probes);
    findings.extend(extra_findings);
    for p in probes {
        for n in &p.notes {
            let tagged = format!("{}px/{}: {n}", p.width, p.theme);
            if !notes.iter().any(|x| x.ends_with(n.as_str())) {
                notes.push(tagged);
            }
        }
        if !p.scheme.is_empty() && p.scheme != p.theme {
            notes.push(format!("{}px/{}: l'émulation du thème n'a pas pris (matchMedia indique « {} »)", p.width, p.theme, p.scheme));
        }
    }
    let (findings, summary) = summarize(findings, max_findings);
    Review {
        schema: SCHEMA.into(),
        url: probes.first().map(|p| p.url.clone()).unwrap_or_default(),
        profile: ProfileInfo { name: profile.name.clone(), version: profile.version.max(1) },
        conditions,
        findings,
        summary,
        vision_requests,
        notes,
    }
}

/// Résumé court pour l'agent : 25 lignes au plus (gravité, règle, élément, mesure).
pub fn to_text(review: &Review) -> String {
    let s = &review.summary;
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!(
        "Revue de design « {} » v{} — {} : {} constat(s) (bloquant {}, majeur {}, mineur {}, info {})",
        review.profile.name, review.profile.version, if s.passed { "OK" } else { "ÉCHEC" }, s.total, s.counts.bloquant, s.counts.majeur, s.counts.mineur, s.counts.info
    ));
    let conds: BTreeSet<String> = review.conditions.iter().map(|c| format!("{}/{}", c.width, c.theme)).collect();
    lines.push(format!("{} — conditions : {}", trunc(&review.url, 70), conds.into_iter().collect::<Vec<_>>().join(" ")));
    let shots = review.conditions.iter().filter(|c| c.screenshot.is_some()).count();
    let reserved = 1 + usize::from(!review.vision_requests.is_empty()) + usize::from(shots > 0) + usize::from(!review.notes.is_empty());
    let room = 25usize.saturating_sub(lines.len() + reserved);
    let shown = review.findings.len().min(room);
    let shown = if shown < review.findings.len() { shown.saturating_sub(0) } else { shown };
    for f in review.findings.iter().take(shown) {
        let w = if f.condition.widths.is_empty() { String::new() } else { format!(" [{}]", f.condition.widths.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(",")) };
        lines.push(format!(
            "[{}] {} | {} | {} (mesuré {} / attendu {}){}",
            f.severity,
            f.rule,
            trunc(&f.element.selector, 45),
            trunc(&f.message, 90),
            val_str(&f.measured),
            val_str(&f.expected),
            w
        ));
    }
    let hidden = s.total.saturating_sub(shown);
    if hidden > 0 {
        lines.push(format!("… {hidden} autre(s) constat(s) (voir le JSON du rapport)"));
    } else {
        lines.push("fin des constats".into());
    }
    if !review.vision_requests.is_empty() {
        lines.push(format!("{} demande(s) de jugement visuel à traiter sur les captures (vision_requests)", review.vision_requests.len()));
    }
    if shots > 0 {
        lines.push(format!("{shots} capture(s) enregistrée(s) (chemins dans conditions[].screenshot)"));
    }
    if let Some(n) = review.notes.first() {
        lines.push(format!("note : {} ({} au total)", trunc(n, 90), review.notes.len()));
    }
    lines.truncate(25);
    lines.join("\n")
}

fn val_str(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => trunc(s, 30),
        Value::Array(a) => trunc(&a.iter().map(val_str).collect::<Vec<_>>().join(","), 30),
        other => trunc(&other.to_string(), 30),
    }
}

// ───────────────────────────── exécution navigateur ─────────────────────────────

fn default_height(w: u32) -> u32 {
    if w <= 480 {
        812
    } else if w <= 1024 {
        1024
    } else {
        900
    }
}

async fn set_condition(page: &Page, w: u32, h: u32, theme: &str) -> Result<()> {
    use chromiumoxide::cdp::browser_protocol::emulation::{MediaFeature, SetDeviceMetricsOverrideParams, SetEmulatedMediaParams};
    page.execute(SetDeviceMetricsOverrideParams::new(w as i64, h as i64, 1.0, false)).await.context("Emulation.setDeviceMetricsOverride")?;
    page.execute(SetEmulatedMediaParams::builder().features(vec![MediaFeature::new("prefers-color-scheme", theme)]).build())
        .await
        .context("Emulation.setEmulatedMedia")?;
    Ok(())
}

/// Retire les deux émulations (taille d'écran et thème) ; ne remonte jamais d'erreur.
async fn restore_state(page: &Page) {
    use chromiumoxide::cdp::browser_protocol::emulation::{ClearDeviceMetricsOverrideParams, MediaFeature, SetEmulatedMediaParams};
    let _ = page.execute(ClearDeviceMetricsOverrideParams::default()).await;
    let _ = page.execute(SetEmulatedMediaParams::builder().features(vec![MediaFeature::new("prefers-color-scheme", "")]).build()).await;
}

async fn probe_once(page: &Page, script: &str) -> Result<ProbeResult> {
    let v = page.evaluate(script).await.map_err(|e| anyhow!("sonde de design : évaluation impossible ({e})"))?;
    let text: String = v.into_value::<String>().map_err(|e| anyhow!("sonde de design : résultat illisible ({e})"))?;
    serde_json::from_str(&text).context("sonde de design : JSON de mesure invalide")
}

/// Revue complète : captures multi-largeurs × thèmes, sonde, évaluation, fusion de la vision.
/// L'état du navigateur (taille, thème) est restauré dans TOUS les cas, y compris en cas d'erreur.
pub async fn review_page(page: &Page, profile: &StyleProfile, opts: &ReviewOpts) -> Result<Review> {
    let widths: Vec<u32> = match (&opts.widths, profile.widths.is_empty()) {
        (Some(w), _) if !w.is_empty() => w.clone(),
        (_, false) => profile.widths.clone(),
        _ => vec![375, 768, 1280, 1920],
    };
    let theme_src: Vec<String> = match (&opts.themes, profile.themes.is_empty()) {
        (Some(t), _) if !t.is_empty() => t.clone(),
        (_, false) => profile.themes.clone(),
        _ => vec!["light".into(), "dark".into()],
    };
    let mut themes: Vec<&'static str> = Vec::new();
    for t in &theme_src {
        let n = norm_theme(t).ok_or_else(|| anyhow!("thème inconnu « {t} » (attendu : light ou dark)"))?;
        if !themes.contains(&n) {
            themes.push(n);
        }
    }
    if let Some(w) = widths.iter().find(|w| **w < 200 || **w > 7680) {
        bail!("largeur {w} hors limites (200 à 7680)");
    }
    if opts.save_screenshots {
        tokio::fs::create_dir_all(&opts.out_dir).await.with_context(|| format!("création de {}", opts.out_dir.display()))?;
    }
    let script = probe_script(profile);
    let mut probes: Vec<ProbeResult> = Vec::new();
    let mut conditions: Vec<ConditionInfo> = Vec::new();
    let mut shots: Vec<(u32, String, String)> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    let run: Result<()> = async {
        for &w in &widths {
            let h = default_height(w);
            for &theme in &themes {
                set_condition(page, w, h, theme).await?;
                crate::actions::settle(page, 900).await;
                tokio::time::sleep(Duration::from_millis(250)).await;
                let mut pr = probe_once(page, &script).await?;
                pr.width = w;
                pr.height = h;
                pr.theme = theme.to_string();
                let mut shot_path: Option<String> = None;
                if opts.save_screenshots {
                    match crate::actions::screenshot(page, None, true, w, 85, false).await {
                        Ok(shot) => {
                            use base64::Engine;
                            let bytes = base64::engine::general_purpose::STANDARD.decode(shot.b64.as_bytes()).context("décodage de la capture")?;
                            let path = opts.out_dir.join(format!("design-{w}x{h}-{theme}.jpg"));
                            tokio::fs::write(&path, bytes).await.with_context(|| format!("écriture de {}", path.display()))?;
                            let p = path.to_string_lossy().to_string();
                            shots.push((w, theme.to_string(), p.clone()));
                            shot_path = Some(p);
                        }
                        Err(e) => notes.push(format!("{w}px/{theme}: capture impossible ({e})")),
                    }
                }
                conditions.push(ConditionInfo { width: w, height: h, theme: theme.to_string(), screenshot: shot_path });
                probes.push(pr);
            }
        }
        Ok(())
    }
    .await;
    restore_state(page).await;
    run?;

    let vision_requests = build_vision_requests(profile, &shots);
    let mut extra: Vec<Finding> = Vec::new();
    if !vision_requests.is_empty() {
        if !opts.save_screenshots {
            notes.push("vision_requests sans capture : save_screenshots=false".into());
        }
        if let Ok(cmd) = std::env::var("SPECTRA_VISION_CMD") {
            if !cmd.trim().is_empty() {
                let payload = json!({
                    "schema": "spectra.design-vision/1",
                    "url": probes.first().map(|p| p.url.clone()).unwrap_or_default(),
                    "profile": {"name": profile.name, "version": profile.version.max(1)},
                    "vision_requests": vision_requests,
                })
                .to_string();
                let reqs = vision_requests.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let out = run_shell_with_timeout(&cmd, &payload, VISION_TIMEOUT)?;
                    parse_vision_output(&out, &reqs)
                })
                .await;
                match res {
                    Ok(Ok(f)) => extra = f,
                    Ok(Err(e)) => notes.push(format!("commande de vision en échec : {e:#}")),
                    Err(e) => notes.push(format!("commande de vision interrompue : {e}")),
                }
            }
        }
    }
    Ok(assemble_review(profile, &probes, conditions, extra, vision_requests, notes, opts.max_findings))
}

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../docs/design-profile.example.json");

    fn rule(kind: &str, params: Value) -> Rule {
        let mut m = Map::new();
        if let Value::Object(o) = params {
            m = o;
        }
        Rule { id: kind.to_string(), kind: kind.to_string(), severity: "majeur".into(), params: m, ..Default::default() }
    }

    fn profile(rules: Vec<Rule>) -> StyleProfile {
        StyleProfile { version: 1, name: "test".into(), rules, ..Default::default() }
    }

    fn probe(width: u32, theme: &str) -> ProbeResult {
        ProbeResult {
            width,
            height: 800,
            theme: theme.into(),
            url: "http://localhost/".into(),
            scheme: theme.into(),
            page: PageMetrics { scroll_w: width as f64, client_w: width as f64, scroll_h: 2000.0, client_h: 800.0 },
            ..Default::default()
        }
    }

    fn el(sel: &str) -> ProbeElement {
        ProbeElement {
            sel: sel.into(),
            tag: "div".into(),
            rect: Rect { x: 10.0, y: 10.0, w: 200.0, h: 50.0 },
            opacity: 1.0,
            font_size: 16.0,
            font_weight: 400.0,
            ..Default::default()
        }
    }

    fn text_el(sel: &str, color: [f64; 4], bg: [f64; 3]) -> ProbeElement {
        ProbeElement { has_text: true, text: "Bonjour".into(), color: Some(color), bg: Some(bg), ..el(sel) }
    }

    fn run(r: Rule, p: ProbeResult) -> Vec<Finding> {
        evaluate_rules(&profile(vec![r]), &[p])
    }

    #[test]
    fn contraste_noir_sur_blanc_vaut_21() {
        assert!((contrast_ratio([0.0, 0.0, 0.0], [255.0, 255.0, 255.0]) - 21.0).abs() < 1e-9);
        assert!((contrast_ratio([255.0; 3], [0.0; 3]) - 21.0).abs() < 1e-9);
        assert!((contrast_ratio([10.0, 20.0, 30.0], [10.0, 20.0, 30.0]) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn contraste_777_sur_blanc_vaut_environ_4_48() {
        let r = contrast_ratio([0x77 as f64; 3], [255.0; 3]);
        assert!((r - 4.48).abs() < 0.01, "ratio = {r}");
    }

    #[test]
    fn regle_contraste_echoue_sur_777_et_passe_sur_767676() {
        let mut p = probe(1280, "light");
        p.elements.push(text_el("p.a", [119.0, 119.0, 119.0, 1.0], [255.0; 3]));
        p.elements.push(text_el("p.b", [118.0, 118.0, 118.0, 1.0], [255.0; 3]));
        let f = run(rule("contrast", json!({})), p);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].element.selector, "p.a");
        assert_eq!(f[0].measured, json!(4.48));
        assert_eq!(f[0].expected, json!(4.5));
        assert_eq!(f[0].severity, "majeur");
    }

    #[test]
    fn contraste_gere_alpha_du_texte_et_grand_texte() {
        // noir à 50 % sur blanc → gris 128 → ≈ 3,95:1
        let mut p = probe(1280, "light");
        p.elements.push(text_el("small", [0.0, 0.0, 0.0, 0.5], [255.0; 3]));
        let mut big = text_el("big", [0.0, 0.0, 0.0, 0.5], [255.0; 3]);
        big.font_size = 28.0;
        p.elements.push(big);
        let f = run(rule("contrast", json!({})), p);
        assert_eq!(f.len(), 1, "le grand texte tolère 3:1 : {f:?}");
        assert_eq!(f[0].element.selector, "small");
        assert!((f[0].measured.as_f64().unwrap() - 3.95).abs() < 0.05);
    }

    #[test]
    fn contraste_ignore_fond_incertain_et_desactive() {
        let mut p = probe(1280, "light");
        let mut e = text_el("hero", [200.0, 200.0, 200.0, 1.0], [255.0; 3]);
        e.bg_uncertain = true;
        p.elements.push(e);
        let mut dis = text_el("btn", [200.0, 200.0, 200.0, 1.0], [255.0; 3]);
        dis.disabled = true;
        p.elements.push(dis);
        assert!(run(rule("contrast", json!({})), p.clone()).is_empty());
        assert_eq!(run(rule("contrast", json!({"include_uncertain": true})), p).len(), 1);
    }

    #[test]
    fn debordement_page_et_coupables() {
        let mut p = probe(375, "light");
        p.page.scroll_w = 520.0;
        let mut culprit = el("img.hero");
        culprit.off = true;
        culprit.rect = Rect { x: 0.0, y: 100.0, w: 520.0, h: 200.0 };
        p.elements.push(culprit);
        let mut drawer = el("nav.drawer");
        drawer.off = true;
        drawer.fixed = true;
        p.elements.push(drawer);
        let f = run(rule("overflow", json!({})), p);
        assert_eq!(f.len(), 2);
        assert!(f.iter().any(|x| x.element.selector == "html" && x.measured == json!(520.0)));
        assert!(f.iter().any(|x| x.element.selector == "img.hero"));
    }

    #[test]
    fn debordement_pas_de_coupable_si_la_page_ne_deborde_pas() {
        let mut p = probe(375, "light");
        let mut e = el("div.offscreen");
        e.off = true;
        p.elements.push(e);
        assert!(run(rule("overflow", json!({})), p).is_empty());
    }

    #[test]
    fn debordement_element_deborde_ou_rogne() {
        let mut p = probe(1280, "light");
        let mut spill = el("button.cta");
        spill.cw = 100.0;
        spill.sw = 160.0;
        spill.overflow_x = "visible".into();
        p.elements.push(spill);
        let mut clip = el("h2.titre");
        clip.cw = 100.0;
        clip.sw = 180.0;
        clip.overflow_x = "hidden".into();
        clip.has_text = true;
        p.elements.push(clip);
        let mut ell = el("span.ellipse");
        ell.cw = 100.0;
        ell.sw = 180.0;
        ell.overflow_x = "hidden".into();
        ell.text_overflow = "ellipsis".into();
        ell.has_text = true;
        p.elements.push(ell);
        let mut ok = el("div.ok");
        ok.cw = 100.0;
        ok.sw = 100.0;
        ok.overflow_x = "visible".into();
        p.elements.push(ok);
        let f = run(rule("overflow", json!({})), p);
        let sels: Vec<&str> = f.iter().map(|x| x.element.selector.as_str()).collect();
        assert_eq!(f.len(), 2, "{sels:?}");
        assert!(sels.contains(&"button.cta") && sels.contains(&"h2.titre"));
    }

    #[test]
    fn cibles_tactiles_taille_minimale() {
        let mut p = probe(375, "light");
        let mut small = el("button.fermer");
        small.interactive = true;
        small.rect = Rect { x: 0.0, y: 0.0, w: 32.0, h: 32.0 };
        p.elements.push(small);
        let mut good = el("a.menu");
        good.interactive = true;
        good.rect = Rect { x: 100.0, y: 0.0, w: 48.0, h: 44.0 };
        p.elements.push(good);
        let mut inl = el("a.lien");
        inl.interactive = true;
        inl.inline = true;
        inl.rect = Rect { x: 0.0, y: 200.0, w: 40.0, h: 16.0 };
        p.elements.push(inl);
        let mut dis = el("button.off");
        dis.interactive = true;
        dis.disabled = true;
        dis.rect = Rect { x: 0.0, y: 400.0, w: 20.0, h: 20.0 };
        p.elements.push(dis);
        let f = run(rule("touch_target", json!({"min_size": 44, "min_gap": 0})), p);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].element.selector, "button.fermer");
        assert_eq!(f[0].measured, json!("32x32"));
    }

    #[test]
    fn cibles_tactiles_ecart_entre_cibles() {
        let mut p = probe(375, "light");
        for (sel, x) in [("a.un", 0.0), ("a.deux", 52.0), ("a.trois", 300.0)] {
            let mut e = el(sel);
            e.interactive = true;
            e.rect = Rect { x, y: 0.0, w: 48.0, h: 48.0 };
            p.elements.push(e);
        }
        // grandes cibles (≥ 44) : exemptées de l'écart par défaut
        assert!(run(rule("touch_target", json!({"min_size": 44, "min_gap": 8})), p.clone()).is_empty());
        let f = run(rule("touch_target", json!({"min_size": 40, "min_gap": 8, "gap_exempt_size": 60})), p);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].element.selector, "a.un");
        assert_eq!(f[0].measured, json!(4.0));
    }

    #[test]
    fn cibles_tactiles_max_viewport_width() {
        let mut p = probe(1280, "light");
        let mut e = el("button.x");
        e.interactive = true;
        e.rect = Rect { x: 0.0, y: 0.0, w: 20.0, h: 20.0 };
        p.elements.push(e);
        assert!(run(rule("touch_target", json!({"max_viewport_width": 768})), p).is_empty());
    }

    #[test]
    fn densite_police_ligne_et_ecran() {
        let mut p = probe(1280, "light");
        let mut tiny = el("small.legal");
        tiny.has_text = true;
        tiny.font_size = 10.0;
        p.elements.push(tiny);
        let mut long = el("p.corps");
        long.has_text = true;
        long.cpl = Some(130);
        p.elements.push(long);
        p.bands = vec![Band { screen: 0, interactive: 31, text_blocks: 12 }, Band { screen: 1, interactive: 5, text_blocks: 40 }];
        let f = run(rule("density", json!({"min_font_px": 12, "max_line_chars": 80, "max_interactive_per_screen": 25, "max_text_blocks_per_screen": 30})), p);
        assert_eq!(f.len(), 4, "{f:?}");
        let inter = f.iter().find(|x| x.measured == json!(31)).unwrap();
        assert!(inter.message.contains("n°1"));
        assert!(f.iter().any(|x| x.element.selector == "small.legal" && x.measured == json!(10.0)));
    }

    #[test]
    fn echelle_d_espacement() {
        let mut p = probe(1280, "light");
        let mut bad = el("div.carte");
        bad.pad = [16.0, 15.0, 16.0, 16.0];
        bad.mar = [0.0, 0.0, 10.0, 0.0];
        bad.gap = [0.0, 12.0];
        p.elements.push(bad);
        let mut good = el("div.ok");
        good.pad = [8.0, 16.0, 8.0, 16.0];
        good.mar = [0.0, 24.0, 0.0, 24.0];
        p.elements.push(good);
        let f = run(rule("spacing_scale", json!({"step": 8})), p.clone());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].element.selector, "div.carte");
        assert!(f[0].message.contains("padding-droite 15px") && f[0].message.contains("margin-bas 10px"));
        // 12 est un multiple de 4 : pas de constat sur le gap avec step 4 ; exceptions autorisées
        let g = run(rule("spacing_scale", json!({"step": 4, "allow": [10, 15]})), p);
        assert!(g.is_empty(), "{g:?}");
    }

    #[test]
    fn palette_interdits_teintes_et_hors_palette() {
        let mut p = probe(1280, "light");
        let mut violet = el("div.promo");
        violet.bg_own = Some([124.0, 58.0, 237.0, 1.0]);
        p.elements.push(violet);
        let mut pur_noir = el("p.noir");
        pur_noir.has_text = true;
        pur_noir.color = Some([0.0, 0.0, 0.0, 1.0]);
        p.elements.push(pur_noir);
        let mut accent = el("a.accent");
        accent.bg_own = Some([10.0, 110.0, 200.0, 1.0]);
        p.elements.push(accent);
        let mut gris = el("div.gris");
        gris.bg_own = Some([200.0, 200.0, 200.0, 1.0]);
        p.elements.push(gris);
        let mut transp = el("div.transp");
        transp.bg_own = Some([255.0, 0.0, 0.0, 0.0]);
        p.elements.push(transp);

        let f = run(rule("palette", json!({"forbidden": ["#000000"], "forbidden_hues": [{"name": "violet", "from": 250, "to": 300}]})), p.clone());
        assert_eq!(f.len(), 2, "{f:?}");
        assert!(f.iter().any(|x| x.element.selector == "div.promo" && x.message.contains("violet")));
        assert!(f.iter().any(|x| x.element.selector == "p.noir" && x.message.contains("interdit")));

        let g = run(rule("palette", json!({"allowed": ["#0a6ec8", "#ffffff"], "tolerance": 10})), p);
        // violet hors palette ; accent dans la palette ; gris ignoré (neutre) ; noir neutre ignoré
        assert_eq!(g.len(), 1, "{g:?}");
        assert_eq!(g[0].element.selector, "div.promo");
        assert_eq!(g[0].measured, json!("#7c3aed"));
    }

    #[test]
    fn typographie_familles_et_tailles() {
        let mut p = probe(1280, "light");
        for (sel, fam, size) in [("h1", "inter", 32.0), ("p", "inter", 16.0), ("span.fun", "comic sans ms", 15.0)] {
            let mut e = el(sel);
            e.has_text = true;
            e.font_family = fam.into();
            e.font_size = size;
            p.elements.push(e);
        }
        p.families = BTreeMap::from([("inter".to_string(), 120), ("comic sans ms".to_string(), 3), ("georgia".to_string(), 1)]);
        let f = run(rule("typography", json!({"allowed_families": ["Inter", "Georgia"], "max_families": 2, "allowed_sizes": [14, 16, 20, 32]})), p);
        let kinds: Vec<&str> = f.iter().map(|x| x.message.as_str()).collect();
        assert_eq!(f.len(), 3, "{kinds:?}");
        assert!(f.iter().any(|x| x.message.contains("comic sans ms") && x.element.selector == "span.fun"));
        assert!(f.iter().any(|x| x.message.contains("3 familles")));
        assert!(f.iter().any(|x| x.message.contains("15px")));
    }

    #[test]
    fn rayons_et_ombres() {
        let mut p = probe(1280, "light");
        let mut round = el("div.round");
        round.radius = 24.0;
        p.elements.push(round);
        let mut pill = el("button.pill");
        pill.radius = 25.0;
        pill.pill = true;
        p.elements.push(pill);
        let mut shadow = el("div.ombre");
        shadow.shadows = vec![Shadow { x: 0.0, y: 24.0, blur: 48.0, spread: 0.0, inset: false, alpha: 0.4 }];
        p.elements.push(shadow);
        let mut glow = el("div.halo");
        glow.shadows = vec![Shadow { x: 0.0, y: 0.0, blur: 20.0, spread: 0.0, inset: false, alpha: 0.2 }];
        p.elements.push(glow);
        let mut ts = el("h1.titre");
        ts.text_shadow = true;
        p.elements.push(ts);
        let f = run(rule("radius_shadow", json!({"max_radius": 12, "max_blur": 30, "max_alpha": 0.3, "forbid_glow": true, "forbid_text_shadow": true})), p.clone());
        let sels: BTreeSet<&str> = f.iter().map(|x| x.element.selector.as_str()).collect();
        assert_eq!(sels, BTreeSet::from(["div.round", "div.ombre", "div.halo", "h1.titre"]), "{f:?}");
        let g = run(rule("radius_shadow", json!({"max_radius": 12, "allow_pill": false})), p.clone());
        assert!(g.iter().any(|x| x.element.selector == "button.pill"));
        let h = run(rule("radius_shadow", json!({"forbid_shadow": true})), p);
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn interdits_css_selecteur_texte_important() {
        let mut p = probe(1280, "light");
        let hit = |rule: &str, idx: usize| ProbeHit { rule: rule.into(), idx, sel: "section.promo".into(), tag: "section".into(), text: "Lorem ipsum dolor".into(), count: 2, ..Default::default() };
        p.css_hits.push(ProbeHit { property: "background-image".into(), value: "linear-gradient(red, blue)".into(), ..hit("no-grad", 0) });
        p.selector_hits.push(hit("no-marquee", 0));
        p.text_hits.push(ProbeHit { matched: "Lorem ipsum".into(), ..hit("no-lorem", 0) });
        p.important = ImportantInfo { inline: 2, sheets: 3, scanned_rules: 100, samples: vec![] };
        let prof = profile(vec![
            Rule { id: "no-grad".into(), kind: "forbid_css".into(), params: json!({"forbid": [{"property": "background-image", "pattern": "gradient", "message": "dégradé décoratif interdit"}]}).as_object().unwrap().clone(), ..Default::default() },
            Rule { id: "no-marquee".into(), kind: "forbid_selector".into(), params: json!({"selectors": ["marquee"]}).as_object().unwrap().clone(), severity: "bloquant".into(), ..Default::default() },
            Rule { id: "no-lorem".into(), kind: "forbid_text_regex".into(), params: json!({"pattern": "lorem ipsum"}).as_object().unwrap().clone(), severity: "mineur".into(), ..Default::default() },
            Rule { id: "no-important".into(), kind: "forbid_important".into(), params: json!({"max": 2}).as_object().unwrap().clone(), severity: "info".into(), ..Default::default() },
        ]);
        let f = evaluate_rules(&prof, &[p]);
        assert_eq!(f.len(), 4, "{f:?}");
        assert_eq!(f[0].severity, "bloquant");
        assert_eq!(f[0].rule, "no-marquee");
        assert!(f.iter().any(|x| x.message == "dégradé décoratif interdit"));
        assert!(f.iter().any(|x| x.rule == "no-lorem" && x.message.contains("Lorem ipsum")));
        assert!(f.iter().any(|x| x.rule == "no-important" && x.measured == json!(5.0)));
    }

    #[test]
    fn config_de_sonde_ne_contient_que_des_donnees() {
        let prof = StyleProfile::from_json(
            r#"{"rules":[{"id":"a","type":"forbid_css","forbid":[{"property":"filter","pattern":"blur\\("}]},
                         {"id":"b","type":"forbid_text_regex","patterns":["lorem","TODO"],"flags":"i"},
                         {"id":"c","type":"forbid_selector","selector":"marquee"},
                         {"id":"d","type":"forbid_important"},
                         {"id":"e","type":"contrast"}]}"#,
        )
        .unwrap();
        let c = probe_config(&prof);
        assert_eq!(c["forbidCss"].as_array().unwrap().len(), 1);
        assert_eq!(c["forbidText"].as_array().unwrap().len(), 2);
        assert_eq!(c["forbidSelectors"][0]["selector"], "marquee");
        assert_eq!(c["important"], true);
        let s = probe_script(&prof);
        assert!(!s.contains(PROBE_MARKER));
        assert!(s.contains("\"blur\\\\(\""), "le motif doit rester une chaîne JSON");
        assert_eq!(PROBE_JS.matches(PROBE_MARKER).count(), 1);
    }

    #[test]
    fn dedoublonnage_sur_plusieurs_largeurs_et_themes() {
        let mk = |w: u32, theme: &str| {
            let mut p = probe(w, theme);
            p.elements.push(text_el("p.faible", [150.0, 150.0, 150.0, 1.0], [255.0; 3]));
            p
        };
        let probes = vec![mk(375, "light"), mk(1280, "light"), mk(375, "dark")];
        let f = evaluate_rules(&profile(vec![rule("contrast", json!({}))]), &probes);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].condition.widths, vec![375, 1280]);
        assert_eq!(f[0].condition.themes, vec!["dark", "light"]);
        assert_eq!(f[0].condition.width, 375);
        assert_eq!(f[0].condition.theme, "dark");
        // l'identifiant est stable d'une exécution à l'autre
        let g = evaluate_rules(&profile(vec![rule("contrast", json!({}))]), &probes);
        assert_eq!(f[0].id, g[0].id);
    }

    #[test]
    fn portee_des_regles_par_largeur_et_theme() {
        let mut p1 = probe(375, "light");
        let mut p2 = probe(1280, "dark");
        for p in [&mut p1, &mut p2] {
            p.elements.push(text_el("p", [200.0, 200.0, 200.0, 1.0], [255.0; 3]));
        }
        let r = rule("contrast", json!({"max_width": 768, "themes": ["clair"]}));
        let f = evaluate_rules(&profile(vec![r]), &[p1, p2]);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].condition.widths, vec![375]);
    }

    #[test]
    fn plafond_par_regle_et_borne_max_findings() {
        let mut p = probe(1280, "light");
        for i in 0..40 {
            let mut e = text_el(&format!("p.n{i}"), [200.0, 200.0, 200.0, 1.0], [255.0; 3]);
            e.rect.y = i as f64;
            p.elements.push(e);
        }
        let f = evaluate_rules(&profile(vec![rule("contrast", json!({"max_per_rule": 10}))]), &[p.clone()]);
        assert_eq!(f.len(), 11, "10 constats + 1 ligne d'omission");
        let last = f.last().unwrap();
        assert_eq!(last.severity, "info");
        assert!(last.message.contains("30 autre"));

        let review = assemble_review(&profile(vec![rule("contrast", json!({"max_per_rule": 100}))]), &[p], vec![], vec![], vec![], vec![], 5);
        assert_eq!(review.findings.len(), 5);
        assert_eq!(review.summary.total, 40);
        assert_eq!(review.summary.omitted, 35);
        assert_eq!(review.summary.counts.majeur, 40);
        assert!(!review.summary.passed);
        assert_eq!(review.schema, "spectra.design-review/1");
    }

    #[test]
    fn regle_inconnue_donne_une_info() {
        let mut p = probe(1280, "light");
        p.elements.push(el("div"));
        let f = run(rule("teleportation", json!({})), p);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].severity, "info");
        assert!(f[0].message.contains("teleportation"));
    }

    #[test]
    fn profil_exemple_se_parse_et_s_evalue() {
        let prof = StyleProfile::from_json(EXAMPLE).expect("profil d'exemple valide");
        assert_eq!(prof.version, 1);
        assert!(!prof.name.is_empty());
        assert!(prof.rules.len() >= 10, "l'exemple couvre tous les types de règle");
        let kinds: BTreeSet<&str> = prof.rules.iter().map(|r| r.kind.as_str()).collect();
        for k in ["contrast", "overflow", "touch_target", "density", "spacing_scale", "palette", "typography", "radius_shadow", "forbid_css", "forbid_selector", "forbid_text_regex", "forbid_important"] {
            assert!(kinds.contains(k), "type {k} absent de l'exemple");
        }
        assert!(!prof.visual_rules.is_empty());
        assert!(prof.visual_rules.iter().all(|v| !v.text.is_empty()));
        let ids: BTreeSet<&str> = prof.rules.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids.len(), prof.rules.len(), "identifiants uniques");
        // pas de profil propriétaire dans l'exemple
        assert!(!EXAMPLE.to_lowercase().contains("astroquest"));
        // un probe vide ne casse rien, la config de sonde est constructible
        let f = evaluate_rules(&prof, &[probe(1280, "light")]);
        assert!(f.is_empty(), "{f:?}");
        let _ = probe_script(&prof);
    }

    #[test]
    fn profil_erreurs_et_valeurs_par_defaut() {
        assert!(StyleProfile::from_json("{").is_err());
        assert!(StyleProfile::from_json(r#"{"version": 9}"#).unwrap_err().to_string().contains("version 9"));
        assert!(StyleProfile::from_json(r#"{"rules":[{"id":"x","type":"contrast"},{"id":"x","type":"overflow"}]}"#).is_err());
        let p = StyleProfile::from_json("{}").unwrap();
        assert_eq!(p.version, 1);
        assert!(p.rules.is_empty());
        let p = StyleProfile::from_json(r#"{"rules":[{"type":"contrast"}]}"#).unwrap();
        assert_eq!(p.rules[0].id, "contrast-1");
        assert!(p.rules[0].enabled);
        assert_eq!(p.rules[0].severity, "majeur");
        let p = StyleProfile::from_json(r#"{"visual_rules":["hiérarchie claire",{"id":"patte","text":"patte maison","question":"Est-ce soigné ?","widths":[1280]}]}"#).unwrap();
        assert_eq!(p.visual_rules[0].text, "hiérarchie claire");
        assert_eq!(p.visual_rules[1].id, "patte");
    }

    #[test]
    fn gravites_normalisees() {
        assert_eq!(norm_severity("Blocker"), "bloquant");
        assert_eq!(norm_severity("minor"), "mineur");
        assert_eq!(norm_severity("???"), "majeur");
        let mut p = probe(1280, "light");
        p.elements.push(text_el("p", [200.0, 200.0, 200.0, 1.0], [255.0; 3]));
        let mut r = rule("contrast", json!({}));
        r.severity = "critical".into();
        assert_eq!(run(r, p).first().unwrap().severity, "bloquant");
    }

    #[test]
    fn demandes_de_vision_et_fusion() {
        let prof = StyleProfile::from_json(
            r#"{"visual_rules":["hiérarchie visuelle claire",{"id":"patte","text":"patte maison","severity":"majeur","widths":[1280],"themes":["light"]}]}"#,
        )
        .unwrap();
        let shots = vec![(375, "light".to_string(), "a.jpg".to_string()), (1280, "light".to_string(), "b.jpg".to_string()), (1280, "dark".to_string(), "c.jpg".to_string())];
        let reqs = build_vision_requests(&prof, &shots);
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].rule, "visual-1");
        assert_eq!(reqs[0].screenshots.len(), 3);
        assert!(reqs[0].question.contains("hiérarchie visuelle claire"));
        assert_eq!(reqs[1].screenshots, vec!["b.jpg"]);
        assert_eq!(reqs[1].severity, "majeur");

        let out = r##"{"findings":[{"rule":"patte","severity":"Major","message":"Titre sans hiérarchie","element":{"selector":"h1","text":"Bienvenue"},"condition":{"width":1280,"theme":"light"}}]}"##;
        let f = parse_vision_output(out, &reqs).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].source, "vision");
        assert_eq!(f[0].severity, "majeur");
        assert!(f[0].id.starts_with("vision-"));
        assert_eq!(f[0].condition.widths, vec![1280]);
        assert!(parse_vision_output("pas du json", &reqs).is_err());
        assert!(parse_vision_output(r#"{"findings":[]}"#, &reqs).unwrap().is_empty());

        let review = assemble_review(&prof, &[probe(1280, "light")], vec![], f, reqs, vec![], 10);
        assert_eq!(review.findings.len(), 1);
        assert_eq!(review.findings[0].source, "vision");
        assert_eq!(review.vision_requests.len(), 2);
    }

    #[test]
    fn rapport_json_stable_et_resume_court() {
        let mut p = probe(375, "light");
        p.page.scroll_w = 600.0;
        p.elements.push(text_el("p.faible", [200.0, 200.0, 200.0, 1.0], [255.0; 3]));
        let prof = profile(vec![rule("contrast", json!({})), rule("overflow", json!({}))]);
        let conds = vec![ConditionInfo { width: 375, height: 812, theme: "light".into(), screenshot: Some("out/design-375x812-light.jpg".into()) }];
        let review = assemble_review(&prof, &[p], conds, vec![], vec![VisionRequest { rule: "v".into(), question: "q".into(), severity: "mineur".into(), screenshots: vec![] }], vec![], 50);
        let j = serde_json::to_value(&review).unwrap();
        for k in ["schema", "url", "profile", "conditions", "findings", "summary", "vision_requests"] {
            assert!(j.get(k).is_some(), "champ {k} manquant");
        }
        assert_eq!(j["schema"], "spectra.design-review/1");
        let f0 = &j["findings"][0];
        for k in ["id", "rule", "severity", "message", "element", "condition", "measured", "expected"] {
            assert!(f0.get(k).is_some(), "champ {k} manquant dans un constat");
        }
        assert!(f0["element"].get("rect").is_some());
        assert!(j["summary"]["counts"].get("bloquant").is_some());
        assert_eq!(j["summary"]["passed"], false);
        // aller-retour
        let back: Review = serde_json::from_value(j).unwrap();
        assert_eq!(back, review);

        let t = to_text(&review);
        assert!(t.lines().count() <= 25);
        assert!(t.contains("ÉCHEC") && t.contains("[majeur] contrast") && t.contains("vision_requests"));
    }

    #[test]
    fn to_text_reste_sous_25_lignes() {
        let mut review = Review { schema: SCHEMA.into(), url: "http://x/".into(), profile: ProfileInfo { name: "p".into(), version: 1 }, ..Default::default() };
        for i in 0..100 {
            review.findings.push(Finding { rule: "r".into(), severity: "mineur".into(), message: format!("constat {i} avec un message assez long pour tester la troncature des lignes du résumé"), ..Default::default() });
        }
        review.summary = Summary { counts: Counts { mineur: 100, ..Default::default() }, total: 100, omitted: 0, passed: true };
        review.vision_requests.push(VisionRequest::default());
        review.notes.push("une note".into());
        review.conditions.push(ConditionInfo { width: 375, height: 812, theme: "dark".into(), screenshot: Some("s.jpg".into()) });
        let t = to_text(&review);
        assert!(t.lines().count() <= 25, "{} lignes", t.lines().count());
        assert!(t.contains("autre(s) constat(s)"));
        assert!(t.contains("note :") && t.contains("capture(s)"));
    }

    #[test]
    fn notes_de_sonde_et_theme_non_pris() {
        let mut p = probe(1280, "dark");
        p.scheme = "light".into();
        p.notes.push("2 shadow root(s) non parcourus".into());
        let review = assemble_review(&profile(vec![]), &[p], vec![], vec![], vec![], vec![], 10);
        assert!(review.notes.iter().any(|n| n.contains("shadow root")));
        assert!(review.notes.iter().any(|n| n.contains("émulation du thème")));
        assert!(review.summary.passed);
    }

    #[test]
    fn resultat_de_sonde_se_deserialise() {
        let json = r##"{"url":"http://x/","inner_w":375,"inner_h":812,"scheme":"dark","page":{"scroll_w":375,"client_w":375,"scroll_h":900,"client_h":812},
          "elements":[{"sel":"button.x","tag":"button","text":"OK","rect":{"x":1,"y":2,"w":30,"h":20},"interactive":true,"color":[0,0,0,1],"bg":[255,255,255],
                       "pad":[4,8,4,8],"mar":[0,0,0,0],"gap":[0,0],"shadows":[{"x":0,"y":1,"blur":2,"spread":0,"inset":false,"alpha":0.1}],"cpl":null,"champ_inconnu":1}],
          "families":{"inter":3},"bands":[{"screen":0,"interactive":1,"text_blocks":0}],"css_hits":[],"important":{"inline":0,"sheets":0,"scanned_rules":5,"samples":[]}}"##;
        let p: ProbeResult = serde_json::from_str(json).unwrap();
        assert_eq!(p.elements[0].rect.w, 30.0);
        assert_eq!(p.elements[0].shadows.len(), 1);
        assert_eq!(p.families["inter"], 3);
        assert_eq!(p.scheme, "dark");
    }

    #[test]
    fn utilitaires_couleur() {
        assert_eq!(parse_hex("#fff"), Some([255.0; 3]));
        assert_eq!(parse_hex("#0a6ec8"), Some([10.0, 110.0, 200.0]));
        assert_eq!(parse_hex("zzz"), None);
        assert_eq!(to_hex([124.0, 58.0, 237.0]), "#7c3aed");
        let (h, s, _) = rgb_to_hsl([124.0, 58.0, 237.0]);
        assert!((h - 262.0).abs() < 2.0 && s > 0.8, "h={h} s={s}");
        let (_, s0, _) = rgb_to_hsl([128.0; 3]);
        assert_eq!(s0, 0.0);
        assert_eq!(trunc("  a   b  ", 10), "a b");
        assert_eq!(trunc(&"x".repeat(100), 60).chars().count(), 60);
    }

    #[test]
    fn themes_normalises() {
        assert_eq!(norm_theme("Sombre"), Some("dark"));
        assert_eq!(norm_theme("light"), Some("light"));
        assert_eq!(norm_theme("sepia"), None);
    }

    /// Sortie RÉELLE de design_probe.js (Chrome 1xx headless, page de test) : le contrat JS ↔ Rust tient.
    #[test]
    fn sortie_reelle_de_la_sonde_est_evaluee() {
        let json = r##"{"url":"file:///x","scheme":"light","page":{"scroll_w":600,"client_w":375,"scroll_h":785,"client_h":785},"elements":[{"sel":"div.card","tag":"div","text":"Carte violette avec halo","rect":{"x":0,"y":213.5,"w":375,"h":50},"interactive":false,"disabled":false,"inline":false,"has_text":true,"fixed":false,"off":false,"color":[255,255,255,1],"bg":[124,58,237],"bg_uncertain":false,"bg_own":[124,58,237,1],"border_color":null,"opacity":1,"font_size":16,"font_weight":400,"font_family":"inter","cpl":null,"sw":375,"cw":375,"overflow_x":"visible","text_overflow":"clip","pad":[16,16,16,16],"mar":[0,0,0,0],"gap":[0,0],"radius":24,"pill":false,"shadows":[{"x":0,"y":0,"blur":20,"spread":0,"inset":false,"alpha":0.5}],"text_shadow":false},{"sel":"p.low","tag":"p","text":"Texte gris clair peu contrasté","rect":{"x":0,"y":69.5,"w":375,"h":44},"interactive":false,"disabled":false,"inline":false,"has_text":true,"fixed":false,"off":false,"color":[153,153,153,1],"bg":[255,255,255],"bg_uncertain":false,"bg_own":[0,0,0,0],"border_color":null,"opacity":1,"font_size":16,"font_weight":400,"font_family":"inter","cpl":null,"sw":375,"cw":375,"overflow_x":"visible","text_overflow":"clip","pad":[13,13,13,13],"mar":[16,0,16,0],"gap":[0,0],"radius":0,"pill":false,"shadows":[],"text_shadow":false}],"families":{"inter":12,"arial":1},"bands":[{"screen":0,"interactive":3,"text_blocks":12}],"important":{"inline":0,"sheets":1,"scanned_rules":9,"samples":[".imp"]}}"##;
        let mut p: ProbeResult = serde_json::from_str(json).expect("la sortie de la sonde se désérialise");
        p.width = 375;
        p.theme = "light".into();
        assert_eq!(p.elements.len(), 2);
        assert_eq!(p.elements[0].shadows[0].blur, 20.0);
        let prof = profile(vec![
            rule("contrast", json!({})),
            rule("overflow", json!({})),
            rule("spacing_scale", json!({"step": 4})),
            rule("palette", json!({"forbidden_hues": [{"name": "violet", "from": 250, "to": 300}]})),
            rule("radius_shadow", json!({"max_radius": 12, "forbid_glow": true})),
            rule("typography", json!({"allowed_families": ["inter"]})),
        ]);
        let f = evaluate_rules(&prof, &[p]);
        let has = |rule: &str, sel: &str| f.iter().any(|x| x.rule == rule && x.element.selector == sel);
        assert!(has("contrast", "p.low"), "{f:?}");
        assert!(has("overflow", "html"));
        assert!(has("spacing_scale", "p.low"));
        assert!(has("palette", "div.card"));
        assert!(has("radius_shadow", "div.card"));
        assert!(has("typography", "html font-family:arial"));
        assert!(!has("contrast", "div.card"), "blanc sur #7c3aed : 5,7:1");
    }

}
