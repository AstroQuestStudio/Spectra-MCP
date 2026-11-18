//! Jauge de coût et budget de jetons par session.
//!
//! Chaque réponse d'outil est comptée (≈ caractères / 3,5 ; une image ≈ 650).
//! Sans limite : rien n'est ajouté aux réponses (sauf `SPECTRA_COST=1`, qui
//! affiche le coût de chaque réponse). Avec une limite (`browser_budget` ou
//! `SPECTRA_BUDGET_TOKENS`) : une courte jauge est ajoutée, et dès 80 % Spectra se
//! met en mode économe (rendu plus court par défaut) au lieu de laisser filer.

use std::collections::HashMap;

const IMAGE_TOKENS: u64 = 650;

#[derive(Default)]
pub struct Budget {
    pub limit: Option<u64>,
    pub used: u64,
    pub calls: u64,
    by_tool: HashMap<String, (u64, u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Ok,
    /// ≥ 80 % de la limite : mode économe.
    Frugal,
    /// ≥ 100 % de la limite.
    Over,
}

pub fn tokens_of(chars: usize, images: usize) -> u64 {
    (chars as f64 / 3.5).round() as u64 + images as u64 * IMAGE_TOKENS
}

impl Budget {
    pub fn from_env() -> Self {
        let limit = std::env::var("SPECTRA_BUDGET_TOKENS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n > 0);
        Budget { limit, ..Default::default() }
    }

    pub fn charge(&mut self, tool: &str, tokens: u64) {
        self.used += tokens;
        self.calls += 1;
        let e = self.by_tool.entry(tool.to_string()).or_insert((0, 0));
        e.0 += 1;
        e.1 += tokens;
    }

    pub fn percent(&self) -> Option<u64> {
        self.limit.map(|l| (self.used * 100) / l.max(1))
    }

    pub fn level(&self) -> Level {
        match self.percent() {
            Some(p) if p >= 100 => Level::Over,
            Some(p) if p >= 80 => Level::Frugal,
            _ => Level::Ok,
        }
    }

    pub fn reset(&mut self) {
        self.used = 0;
        self.calls = 0;
        self.by_tool.clear();
    }

    /// Ligne ajoutée à une réponse (vide si ni limite ni `SPECTRA_COST`).
    pub fn footer(&self, this_call: u64, show_cost: bool) -> String {
        match (self.limit, self.level()) {
            (Some(l), Level::Over) => format!(
                "\n· budget {}/{} jetons — DÉPASSÉ : raisonne par find/diff, ou relève la limite (browser_budget)",
                short(self.used),
                short(l)
            ),
            (Some(l), Level::Frugal) => format!(
                "\n· budget {}/{} ({} %) — mode économe : rendus raccourcis",
                short(self.used),
                short(l),
                self.percent().unwrap_or(0)
            ),
            (Some(l), Level::Ok) => format!("\n· budget {}/{} ({} %)", short(self.used), short(l), self.percent().unwrap_or(0)),
            (None, _) if show_cost => format!("\n· {this_call} jetons"),
            _ => String::new(),
        }
    }

    pub fn report(&self) -> String {
        let mut rows: Vec<(&String, &(u64, u64))> = self.by_tool.iter().collect();
        rows.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
        let mut s = match self.limit {
            Some(l) => format!(
                "budget: {} / {} jetons ({} %), {} appels",
                short(self.used),
                short(l),
                self.percent().unwrap_or(0),
                self.calls
            ),
            None => format!("sans limite: {} jetons utilisés, {} appels", short(self.used), self.calls),
        };
        for (name, (n, t)) in rows.into_iter().take(6) {
            s.push_str(&format!("\n  {name}: {n} appel(s), {} jetons (moy. {})", short(*t), t / (*n).max(1)));
        }
        s
    }
}

fn short(n: u64) -> String {
    if n >= 10_000 {
        format!("{}k", n / 1000)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn niveaux_et_jauge() {
        let mut b = Budget { limit: Some(1000), ..Default::default() };
        b.charge("browser_snapshot", 500);
        assert_eq!(b.level(), Level::Ok);
        b.charge("browser_snapshot", 350);
        assert_eq!(b.level(), Level::Frugal);
        assert!(b.footer(350, false).contains("mode économe"));
        b.charge("browser_find", 200);
        assert_eq!(b.level(), Level::Over);
        assert!(b.footer(200, false).contains("DÉPASSÉ"));
        b.reset();
        assert_eq!(b.level(), Level::Ok);
    }

    #[test]
    fn sans_limite_rien_sauf_cout() {
        let b = Budget::default();
        assert_eq!(b.footer(12, false), "");
        assert!(b.footer(12, true).contains("12 jetons"));
    }

    #[test]
    fn jetons_images() {
        assert_eq!(tokens_of(350, 1), 100 + IMAGE_TOKENS);
    }
}
