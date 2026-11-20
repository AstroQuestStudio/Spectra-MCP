//! Noms de recettes, de références visuelles et de fichiers générés : jamais un chemin.
//!
//! Un nom vient d'un paramètre d'outil, donc potentiellement d'une page qui a manipulé l'agent
//! (« lance la recette ../../x »). Deux outils :
//!  - `safe_file_stem` : transforme n'importe quelle chaîne en nom de fichier sûr (compatible avec les
//!    recettes déjà enregistrées : lettres, chiffres, `-` et `_`, le reste devient `_`) ;
//!  - `validate_name` : REFUSE (au lieu de réécrire) tout nom qui contient `..`, un séparateur, un
//!    caractère de contrôle, un nom réservé Windows, ou qui est vide ou trop long. À utiliser pour ce que
//!    Node exécutera (`.spectra/recipes/<nom>.mjs`), où un nom réécrit en silence désignerait un autre script.
//!  - `contained` : le chemin final, une fois résolu (liens symboliques compris), reste sous le dossier de base.

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

pub const MAX_NAME: usize = 80;

const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn is_reserved(stem: &str) -> bool {
    let s = stem.split('.').next().unwrap_or(stem).to_ascii_lowercase();
    RESERVED.contains(&s.as_str())
}

/// Nom de fichier sûr, jamais vide (`recette` à défaut), borné à `MAX_NAME` caractères.
pub fn safe_file_stem(name: &str) -> String {
    let mut s: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(MAX_NAME).collect();
    if s.trim_matches('_').is_empty() {
        s = "recette".to_string();
    }
    if is_reserved(&s) {
        s.insert(0, '_');
    }
    s
}

/// Nom accepté tel quel ou refus explicite. Autorisés : lettres, chiffres, `-`, `_`, `.` (jamais en tête, jamais `..`).
pub fn validate_name(name: &str) -> Result<&str> {
    if name.is_empty() {
        bail!("nom vide");
    }
    if name.chars().count() > MAX_NAME {
        bail!("nom trop long (max {MAX_NAME} caractères)");
    }
    if name.contains("..") {
        bail!("nom « {name} » refusé : « .. » interdit");
    }
    if name.starts_with('.') || name.ends_with('.') || name.ends_with(' ') {
        bail!("nom « {name} » refusé : ne peut ni commencer ni finir par un point ou une espace");
    }
    for c in name.chars() {
        if c.is_control() {
            bail!("nom refusé : caractère de contrôle interdit");
        }
        if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') {
            bail!("nom « {name} » refusé : le caractère « {c} » est interdit (pas de séparateur de chemin)");
        }
        if !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ')) {
            bail!("nom « {name} » refusé : caractère « {c} » non permis (lettres, chiffres, - _ . espace)");
        }
    }
    if is_reserved(name) {
        bail!("nom « {name} » refusé : nom réservé du système");
    }
    Ok(name)
}

/// Vérifie que `path` (qui doit exister) est bien SOUS `base` une fois les liens symboliques résolus.
pub fn contained(base: &Path, path: &Path) -> Result<PathBuf> {
    let b = base.canonicalize().map_err(|e| anyhow::anyhow!("dossier {} illisible: {e}", base.display()))?;
    let p = path.canonicalize().map_err(|e| anyhow::anyhow!("{} introuvable: {e}", path.display()))?;
    if !p.starts_with(&b) {
        bail!("{} sort du dossier autorisé {}", p.display(), b.display());
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_stem() {
        assert_eq!(safe_file_stem("ma-recette_1"), "ma-recette_1");
        assert_eq!(safe_file_stem("../../x"), "______x");
        assert_eq!(safe_file_stem("a/b\\c"), "a_b_c");
        assert_eq!(safe_file_stem(""), "recette");
        assert_eq!(safe_file_stem("..."), "recette");
        assert_eq!(safe_file_stem("con"), "_con");
        assert_eq!(safe_file_stem("a\u{0}b\nc"), "a_b_c");
        assert_eq!(safe_file_stem(&"x".repeat(500)).chars().count(), MAX_NAME);
        assert_eq!(safe_file_stem("é-ok"), "é-ok");
    }

    #[test]
    fn validate_refuse() {
        for bad in [
            "", "..", "../x", "a/b", "a\\b", ".cache", "x.", "a..b", "C:x", "con", "NUL.mjs", "a\nb", "a\u{0}b", "a|b", "a<b", "a*b", "a?b", "a\"b", "~/x", "x;rm", "x$y", "x`y", "x%2e", "x&y",
        ] {
            assert!(validate_name(bad).is_err(), "devrait être refusé : {bad:?}");
        }
        assert!(validate_name(&"a".repeat(MAX_NAME + 1)).is_err());
    }

    #[test]
    fn validate_accepte() {
        for ok in ["login", "parcours-1", "Parcours_final", "v1.2", "ma recette", "été"] {
            assert_eq!(validate_name(ok).unwrap(), ok);
        }
    }

    #[test]
    fn contenu_dans_le_dossier() {
        let base = std::env::temp_dir().join(format!("spectra-names-{}", std::process::id()));
        let sub = base.join("recipes");
        std::fs::create_dir_all(&sub).unwrap();
        let ok = sub.join("a.mjs");
        std::fs::write(&ok, "x").unwrap();
        let outside = base.join("secret.mjs");
        std::fs::write(&outside, "x").unwrap();
        assert!(contained(&sub, &ok).is_ok());
        assert!(contained(&sub, &sub.join("..").join("secret.mjs")).is_err());
        assert!(contained(&sub, &sub.join("absent.mjs")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
