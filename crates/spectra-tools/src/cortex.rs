//! Pont Spectra → Cortex : de « cet élément dans la page » à « ce fichier, cette
//! fonction ». On ne parse pas la sortie de Cortex (fragile) : on en garde les
//! premières lignes utiles, déjà prévues pour un agent.

use spectra_cdp::source::{relative_to, SourceHints};
use std::path::PathBuf;
use std::time::Duration;
use tokio::process::Command;

/// Nom du projet Cortex pour ce dossier : `SPECTRA_CORTEX_PROJECT`, sinon
/// `.spectra/config.json` (`{"cortex": "AstroQuest"}`), sinon le nom du dossier.
pub fn cortex_project(project_dir: &str) -> String {
    if let Ok(p) = std::env::var("SPECTRA_CORTEX_PROJECT") {
        if !p.trim().is_empty() {
            return p.trim().to_string();
        }
    }
    let cfg = PathBuf::from(project_dir).join(".spectra").join("config.json");
    if let Ok(t) = std::fs::read_to_string(&cfg) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
            if let Some(s) = v["cortex"].as_str() {
                return s.to_string();
            }
        }
    }
    PathBuf::from(project_dir)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn cortex_binary() -> String {
    // `cortex` est dans le PATH ; sous Windows on essaie aussi le dossier d'installation.
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let p = PathBuf::from(home).join(".cortex").join("bin").join(if cfg!(windows) { "cortex.exe" } else { "cortex" });
        if p.exists() {
            return p.to_string_lossy().to_string();
        }
    }
    "cortex".to_string()
}

async fn run(args: &[String]) -> Option<(bool, String)> {
    let out = tokio::time::timeout(Duration::from_secs(20), Command::new(cortex_binary()).args(args).output()).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    Some((out.status.success(), text))
}

fn keep(text: &str, max_lines: usize) -> Vec<String> {
    text.lines()
        .map(|l| l.trim_end())
        .filter(|l| !l.is_empty() && !l.starts_with("[cortex]") && !l.starts_with("next :") && !l.starts_with("[cortex "))
        .take(max_lines)
        .map(|l| l.chars().take(170).collect::<String>())
        .collect()
}

/// Cherche le code derrière des indices. Essaie `cortex ui` (résolution des textes
/// d'interface, de l'i18n, des data-testid) ; à défaut, `cortex find` sur les noms
/// de composants et le texte.
pub async fn lookup(project_dir: &str, hints: &SourceHints, extra_text: Option<&str>) -> Vec<String> {
    let proj = cortex_project(project_dir);
    if proj.is_empty() {
        return Vec::new();
    }
    let mut args: Vec<String> = vec!["ui".into()];
    let text = extra_text.map(|s| s.to_string()).unwrap_or_else(|| hints.text.clone());
    if !text.trim().is_empty() {
        args.push(text.trim().chars().take(80).collect());
    } else {
        args.push(String::new());
    }
    for k in ["data-testid", "data-test", "data-cy"] {
        if let Some(v) = hints.attrs.get(k) {
            args.push("--testid".into());
            args.push(v.clone());
        }
    }
    if let Some(v) = hints.attrs.get("aria-label") {
        args.push("--aria".into());
        args.push(v.clone());
    }
    if let Some(v) = hints.attrs.get("id") {
        args.push("--id".into());
        args.push(v.clone());
    }
    if !hints.comps.is_empty() {
        args.push("--component".into());
        args.push(hints.comps.iter().take(3).cloned().collect::<Vec<_>>().join(","));
    }
    args.push("-p".into());
    args.push(proj.clone());
    if let Some((true, out)) = run(&args).await {
        let k = keep(&out, 7);
        if !k.is_empty() {
            return k;
        }
    }
    // Repli : Cortex sans la commande `ui` (version plus ancienne).
    let mut q = String::new();
    if let Some(c) = hints.comps.first() {
        q.push_str(c);
        q.push(' ');
    }
    q.push_str(&text);
    if q.trim().is_empty() {
        return Vec::new();
    }
    let fargs = vec!["find".to_string(), q.trim().to_string(), "-p".into(), proj];
    match run(&fargs).await {
        Some((true, out)) => keep(&out, 5),
        _ => Vec::new(),
    }
}

/// Mise en forme finale d'une réponse `browser_source`.
pub fn format_answer(root: &str, element: &str, hints: &SourceHints, code: &[String]) -> String {
    let mut s = String::from(element);
    if let Some(src) = &hints.src {
        s.push_str(&format!("\nsource exacte (React dev) : {}:{}", relative_to(root, &src.file), src.line));
    } else if hints.comps.is_empty() {
        s.push_str("\n(pas d'information React sur cet élément : build de production ou page non React)");
    }
    if !hints.comps.is_empty() {
        s.push_str(&format!("\ncomposants (du plus proche au plus lointain) : {}", hints.comps.iter().take(6).cloned().collect::<Vec<_>>().join(" › ")));
    }
    let mut keys: Vec<String> = Vec::new();
    for k in ["data-testid", "id", "aria-label"] {
        if let Some(v) = hints.attrs.get(k) {
            keys.push(format!("{k}=\"{v}\""));
        }
    }
    if !keys.is_empty() {
        s.push_str(&format!("\nrepères : {}", keys.join(" ")));
    }
    if code.is_empty() {
        s.push_str("\nCortex : aucun résultat (projet non indexé ? voir .spectra/config.json)");
    } else {
        s.push_str("\nCortex :");
        for l in code {
            s.push_str(&format!("\n  {l}"));
        }
    }
    s
}
