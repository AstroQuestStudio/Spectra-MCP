//! Dossier de PREUVES d'une recette rejouée (`browser_prove`).
//!
//! Un dossier `<projet>/.spectra/proofs/<étiquette>/` contient :
//!   - `proof.json` : le rapport, schéma `spectra.proof/1` (voir docs/FORMATS.md) ;
//!   - `00-start.jpg` : l'écran avant la première étape ;
//!   - `NN-after.jpg` : l'écran après l'étape NN (l'« avant » de l'étape NN+1 est l'« après » de NN : même fichier).
//! Les chemins du JSON sont RELATIFS au dossier ; `dir` donne le dossier absolu.

use anyhow::{Context, Result};
use chromiumoxide::page::Page;
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const SCHEMA: &str = "spectra.proof/1";

#[derive(Debug, Clone, Serialize)]
pub struct StepProof {
    pub index: usize,
    /// nav | click | hover | fill | select | check | press | wait | expect | expect_not
    pub op: String,
    pub desc: String,
    pub ok: bool,
    /// Étape facultative absente : passée sans bruit.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Cible réparée automatiquement (libellé voisin), le cas échéant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub healed: Option<String>,
    pub ms: u64,
    /// Capture avant l'étape (= après la précédente, ou `00-start.jpg`).
    pub before: Option<String>,
    /// Capture après l'étape (absente si la capture a échoué).
    pub after: Option<String>,
    pub url_after: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProofReport {
    pub schema: &'static str,
    pub recipe: String,
    pub project: String,
    pub dir: String,
    pub started_ms: u64,
    pub duration_ms: u64,
    /// pass | fail
    pub result: &'static str,
    pub steps_total: usize,
    pub steps_done: usize,
    /// Étape en échec (index base 0) et cause, si fail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_step: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub steps: Vec<StepProof>,
    /// Entrées de la console de niveau error (avec pile structurée, voir spectra.console/1).
    pub console_errors: Vec<spectra_cdp::console::ConsoleEntry>,
    /// Requêtes en échec (HTTP ≥ 400 ou échec réseau) pendant le parcours.
    pub failed_requests: Vec<spectra_cdp::network::FailedRequest>,
    /// Requêtes refusées par la politique réseau.
    pub blocked_requests: Vec<spectra_cdp::observers::BlockedRequest>,
    /// Dialogues JavaScript rencontrés.
    pub dialogs: Vec<spectra_cdp::dialogs::DialogRecord>,
    pub final_screenshot: Option<String>,
    pub report: String,
}

pub struct Collector {
    pub dir: PathBuf,
    pub steps: Vec<StepProof>,
    last_shot: Option<String>,
}

impl Collector {
    pub async fn start(page: &Page, dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
        let mut c = Collector { dir: dir.to_path_buf(), steps: Vec::new(), last_shot: None };
        c.last_shot = c.shoot(page, "00-start.jpg").await;
        Ok(c)
    }

    async fn shoot(&self, page: &Page, name: &str) -> Option<String> {
        let shot = spectra_cdp::actions::screenshot(page, None, false, 1024, 60, false).await.ok()?;
        let bytes = base64_decode(&shot.b64)?;
        std::fs::write(self.dir.join(name), bytes).ok()?;
        Some(name.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn step_done(&mut self, page: &Page, index: usize, op: &str, desc: String, ok: bool, skipped: bool, error: Option<String>, healed: Option<String>, ms: u64) {
        let name = format!("{:02}-after.jpg", index + 1);
        let after = self.shoot(page, &name).await;
        let url_after = page.url().await.ok().flatten();
        let before = self.last_shot.clone();
        if after.is_some() {
            self.last_shot = after.clone();
        }
        self.steps.push(StepProof { index, op: op.to_string(), desc, ok, skipped, error, healed, ms, before, after, url_after });
    }

    pub fn last_screenshot(&self) -> Option<String> {
        self.last_shot.clone()
    }
}

fn base64_decode(b64: &str) -> Option<Vec<u8>> {
    // décodage sans dépendance supplémentaire (alphabet standard, avec ou sans bourrage)
    let mut out = Vec::with_capacity(b64.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in b64.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Dossier de preuves : `<projet>/.spectra/proofs/<étiquette>` ; étiquette validée (jamais un chemin).
pub fn proof_dir(project_dir: &str, label: &str) -> Result<PathBuf> {
    let label = spectra_cdp::names::validate_name(label).with_context(|| "étiquette de preuve invalide")?;
    Ok(PathBuf::from(project_dir).join(".spectra").join("proofs").join(label))
}

/// Rejoue la recette `name` et écrit le dossier de preuves. `label` : nom du sous-dossier (défaut `<recette>-<ms>`).
pub async fn run_proof(
    session: &crate::scope::Scoped,
    project_dir: &str,
    name: &str,
    args: &std::collections::HashMap<String, String>,
    page_id: Option<&str>,
    label: Option<&str>,
) -> Result<ProofReport> {
    let recipe = crate::rec::load(project_dir, name)?;
    let resolved = crate::rec::resolve_vars(&recipe, args)?;
    let started_ms = spectra_cdp::console::now_ms();
    let label = match label {
        Some(l) => l.to_string(),
        None => format!("{}-{started_ms}", spectra_cdp::names::safe_file_stem(&recipe.name)),
    };
    let dir = proof_dir(project_dir, &label)?;
    let project = project_dir.to_string();
    let recipe_name = recipe.name.clone();
    let dir_for_report = dir.clone();
    session
        .with_page(page_id, move |page| async move {
            let t0 = std::time::Instant::now();
            let target = page.target_id().inner().to_string();
            let console_mark = spectra_cdp::console::now_ms();
            let net_mark = match spectra_cdp::observers::network_buffer_for(&page).await {
                Some(b) => b.lock().await.mark(),
                None => 0,
            };
            let mut collector = Collector::start(&page, &dir).await?;
            let rep = crate::rec::replay_ex(&page, &resolved, Some(&mut collector)).await;
            let console_errors = match spectra_cdp::observers::console_buffer_for(&page).await {
                Some(b) => b.lock().await.messages(Some(spectra_cdp::console::ConsoleLevel::Error), Some(console_mark)),
                None => Vec::new(),
            };
            let failed_requests = match spectra_cdp::observers::network_buffer_for(&page).await {
                Some(b) => b.lock().await.failed_since(net_mark),
                None => Vec::new(),
            };
            let blocked_requests = spectra_cdp::observers::blocked_since(&target, started_ms);
            let dialogs: Vec<_> = spectra_cdp::dialogs::history(&target).into_iter().filter(|d| d.ts >= started_ms).collect();
            let pass = rep.passed();
            let report_path = dir.join("proof.json");
            let report = ProofReport {
                schema: SCHEMA,
                recipe: recipe_name,
                project,
                dir: dir.to_string_lossy().to_string(),
                started_ms,
                duration_ms: t0.elapsed().as_millis() as u64,
                result: if pass { "pass" } else { "fail" },
                steps_total: rep.total,
                steps_done: rep.done,
                failed_step: rep.fail.as_ref().map(|f| f.index),
                failure: rep.fail.as_ref().map(|f| format!("{} : {}", f.desc, f.reason)),
                steps: collector.steps.clone(),
                console_errors,
                failed_requests,
                blocked_requests,
                dialogs,
                final_screenshot: collector.last_screenshot(),
                report: report_path.to_string_lossy().to_string(),
            };
            std::fs::write(&report_path, serde_json::to_string_pretty(&report)?).with_context(|| format!("écriture de {}", report_path.display()))?;
            Ok(report)
        })
        .await
        .with_context(|| format!("preuve dans {}", dir_for_report.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_aller_retour() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64_decode("").unwrap(), Vec::<u8>::new());
        assert!(base64_decode("a$b").is_none());
    }

    #[test]
    fn etiquette_jamais_un_chemin() {
        assert!(proof_dir("C:/p", "../x").is_err());
        assert!(proof_dir("C:/p", "a/b").is_err());
        let d = proof_dir("C:/p", "login-1700").unwrap();
        assert!(d.ends_with("login-1700") && d.to_string_lossy().contains("proofs"));
    }

    #[test]
    fn rapport_json_stable() {
        let r = ProofReport {
            schema: SCHEMA,
            recipe: "login".into(),
            project: "C:/p".into(),
            dir: "C:/p/.spectra/proofs/x".into(),
            started_ms: 1,
            duration_ms: 2,
            result: "pass",
            steps_total: 1,
            steps_done: 1,
            failed_step: None,
            failure: None,
            steps: vec![StepProof { index: 0, op: "click".into(), desc: "d".into(), ok: true, skipped: false, error: None, healed: None, ms: 3, before: Some("00-start.jpg".into()), after: Some("01-after.jpg".into()), url_after: None }],
            console_errors: vec![],
            failed_requests: vec![],
            blocked_requests: vec![],
            dialogs: vec![],
            final_screenshot: Some("01-after.jpg".into()),
            report: "proof.json".into(),
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["schema"], "spectra.proof/1");
        assert_eq!(v["steps"][0]["before"], "00-start.jpg");
        assert!(v.get("failed_step").is_none());
        assert!(v["steps"][0].get("skipped").is_none());
    }
}
