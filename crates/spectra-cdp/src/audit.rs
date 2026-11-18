//! Audit accessibilité + performance en un appel, avec refs et score.
//! La détection est dans `audit.js` (évalué dans la page) ; ici : mise en forme,
//! refs stables sur les éléments fautifs, score.

use anyhow::{Context, Result};
use chromiumoxide::page::Page;
use serde_json::Value;

const AUDIT_JS: &str = include_str!("audit.js");

pub struct AuditOpts {
    pub a11y: bool,
    pub perf: bool,
}

pub struct AuditReport {
    pub text: String,
    /// 0-100 (accessibilité).
    pub score: u32,
    pub critical: usize,
    pub serious: usize,
    /// Premières lignes fautives avec leur ref (pour la recherche du code source).
    pub culprits: Vec<(String, String)>,
}

fn weight(sev: &str) -> f64 {
    match sev {
        "critical" => 8.0,
        "serious" => 5.0,
        _ => 2.0,
    }
}

/// Note 0-100 : chaque règle fautive pèse selon sa gravité, un peu plus quand
/// elle touche beaucoup d'éléments (plafonné).
pub fn score_of(issues: &[(String, u64)]) -> u32 {
    let mut pen = 0.0;
    for (sev, n) in issues {
        pen += weight(sev) * (1.0 + (*n).min(10) as f64 / 10.0);
    }
    (100.0 - pen).clamp(0.0, 100.0).round() as u32
}

fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.1} s", ms / 1000.0)
    } else {
        format!("{} ms", ms.round() as i64)
    }
}

pub async fn audit_page(page: &Page, o: &AuditOpts) -> Result<AuditReport> {
    let raw: String = page
        .evaluate(AUDIT_JS)
        .await
        .context("l'audit n'a pas pu s'exécuter dans la page")?
        .into_value()
        .context("résultat d'audit illisible")?;
    let v: Value = serde_json::from_str(&raw)?;
    let url = page.url().await.ok().flatten().unwrap_or_default();

    let nodes = crate::snapshot::fetch_nodes(page).await?;
    let target = page.target_id().inner().to_string();
    let mut refs = crate::refs::take(&target).await;

    let issues = v["issues"].as_array().cloned().unwrap_or_default();
    let mut sev_n: Vec<(String, u64)> = Vec::new();
    let (mut critical, mut serious) = (0usize, 0usize);
    let mut lines: Vec<String> = Vec::new();
    let mut culprits: Vec<(String, String)> = Vec::new();
    let page_level = ["lang", "title", "viewport", "main", "h1", "h1-multi"];

    if o.a11y {
        for it in &issues {
            let sev = it["sev"].as_str().unwrap_or("moderate");
            let rule = it["rule"].as_str().unwrap_or("");
            let n = it["n"].as_u64().unwrap_or(1);
            sev_n.push((sev.to_string(), n));
            match sev {
                "critical" => critical += 1,
                "serious" => serious += 1,
                _ => {}
            }
            let mark = if sev == "moderate" { "!" } else { "✗" };
            let count = if n > 1 { format!("{n}× ") } else { String::new() };
            let mut line = format!("{mark} {count}{}", it["msg"].as_str().unwrap_or(""));
            if !page_level.contains(&rule) {
                let mut idxs: Vec<i64> = vec![it["i"].as_i64().unwrap_or(-1)];
                if let Some(more) = it["more"].as_array() {
                    idxs.extend(more.iter().filter_map(|x| x.as_i64()));
                }
                let mut shown = Vec::new();
                for i in idxs.into_iter().filter(|i| *i >= 0).take(3) {
                    if let Some(bid) = crate::snapshot::backend_of_expr(page, &format!("window.__spAudit[{i}]")).await {
                        if let Some(d) = crate::lens::describe(&nodes, &mut refs, bid) {
                            culprits.push((rule.to_string(), d.clone()));
                            shown.push(d);
                        }
                    }
                }
                if !shown.is_empty() {
                    line.push_str(&format!(" → {}", shown.join(" ")));
                }
            }
            lines.push(line);
        }
    }
    crate::refs::put(&target, refs).await;

    let score = score_of(&sev_n);
    let p = &v["perf"];
    let mut head = format!("audit {}", short_url(&url));
    if o.a11y {
        head.push_str(&format!(" — a11y {score}/100"));
        if critical + serious > 0 {
            head.push_str(&format!(" ({critical} critique(s), {serious} sérieux)"));
        }
    }
    let mut perf_bits: Vec<String> = Vec::new();
    if o.perf {
        if let Some(l) = p["lcp"].as_f64().filter(|l| *l > 0.0) {
            perf_bits.push(format!("LCP {}{}", fmt_ms(l), if l > 2500.0 { " (lent)" } else { "" }));
        }
        if let Some(c) = p["cls"].as_f64() {
            perf_bits.push(format!("CLS {c}{}", if c > 0.1 { " (instable)" } else { "" }));
        }
        if let (Some(kb), Some(req)) = (p["kb"].as_u64(), p["req"].as_u64()) {
            perf_bits.push(format!("{} Ko / {req} req{}", kb, if kb > 3000 { " (lourd)" } else { "" }));
        }
        if let Some(d) = p["dom"].as_u64() {
            perf_bits.push(format!("DOM {d}{}", if d > 1500 { " (gros)" } else { "" }));
        }
        if !perf_bits.is_empty() {
            head.push_str(&format!(" · perf {}", perf_bits.join(" · ")));
        }
    }
    let mut text = head;
    if lines.is_empty() && o.a11y {
        text.push_str("\n✓ aucun défaut détecté");
    }
    for l in &lines {
        text.push('\n');
        text.push_str(l);
    }
    if o.perf {
        let mut t = Vec::new();
        for (k, label) in [("ttfb", "TTFB"), ("dcl", "DCL"), ("load", "load")] {
            if let Some(x) = p[k].as_f64() {
                t.push(format!("{label} {}", fmt_ms(x)));
            }
        }
        if !t.is_empty() {
            text.push_str(&format!("\nchargement: {}", t.join(" · ")));
        }
        if let Some(top) = p["top"].as_array() {
            let big: Vec<String> = top
                .iter()
                .filter(|r| r["kb"].as_u64().unwrap_or(0) >= 100)
                .map(|r| format!("{} {} Ko", r["u"].as_str().unwrap_or(""), r["kb"]))
                .collect();
            if !big.is_empty() {
                text.push_str(&format!("\nplus lourds: {}", big.join(", ")));
            }
        }
    }
    let unknown = v["stats"]["contrastUnknown"].as_u64().unwrap_or(0);
    if o.a11y && unknown > 0 {
        text.push_str(&format!("\n(contraste non vérifiable sur {unknown} texte(s) : dégradé ou image en fond)"));
    }
    Ok(AuditReport { text, score, critical, serious, culprits })
}

fn short_url(u: &str) -> String {
    if u.starts_with("data:") {
        return "data:…".to_string();
    }
    u.chars().take(120).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_decroit_avec_la_gravite() {
        assert_eq!(score_of(&[]), 100);
        let a = score_of(&[("moderate".into(), 1)]);
        let b = score_of(&[("critical".into(), 1)]);
        assert!(a > b);
        let many: Vec<(String, u64)> = (0..20).map(|_| ("critical".to_string(), 50)).collect();
        assert!(score_of(&many) == 0);
    }

    #[test]
    fn plus_d_elements_pese_plus() {
        assert!(score_of(&[("serious".into(), 1)]) > score_of(&[("serious".into(), 10)]));
    }
}
