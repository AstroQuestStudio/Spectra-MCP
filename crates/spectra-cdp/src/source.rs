//! Retrouver d'où vient un élément affiché : indices lus dans la page (fichier et
//! ligne JSX en développement via la fibre React, composants parents, data-testid,
//! id, classes, texte). Le rapprochement avec le code (Cortex) se fait côté serveur.

use anyhow::{Context, Result};
use chromiumoxide::cdp::browser_protocol::dom::{BackendNodeId, ResolveNodeParams};
use chromiumoxide::cdp::js_protocol::runtime::CallFunctionOnParams;
use chromiumoxide::page::Page;
use serde::Deserialize;

const SOURCE_FN: &str = r#"function () {
  const el = this;
  const out = { comps: [], src: null, attrs: {}, cls: [], text: '' };
  for (const a of ['data-testid', 'data-test', 'data-cy', 'id', 'aria-label', 'name', 'placeholder', 'href'])
    if (el.getAttribute && el.getAttribute(a)) out.attrs[a] = String(el.getAttribute(a)).slice(0, 80);
  out.cls = (typeof el.className === 'string' ? el.className : '').split(/\s+/).filter(Boolean).slice(0, 8);
  out.text = ((el.innerText || el.textContent || '') + '').replace(/\s+/g, ' ').trim().slice(0, 80);
  out.tag = (el.tagName || '').toLowerCase();
  const key = Object.keys(el).find((k) => k.startsWith('__reactFiber$'));
  if (key) {
    let f = el[key], guard = 0;
    while (f && guard++ < 80) {
      const t = f.type;
      const name = typeof t === 'function' ? (t.displayName || t.name) : t && (t.displayName || (t.render && (t.render.displayName || t.render.name)));
      if (name && /^[A-Z]/.test(name) && !out.comps.includes(name)) out.comps.push(name);
      if (!out.src && f._debugSource) out.src = { file: f._debugSource.fileName, line: f._debugSource.lineNumber };
      f = f.return;
    }
  }
  return JSON.stringify(out);
}"#;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SrcPos {
    pub file: String,
    pub line: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SourceHints {
    #[serde(default)]
    pub comps: Vec<String>,
    pub src: Option<SrcPos>,
    #[serde(default)]
    pub attrs: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub cls: Vec<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub tag: String,
}

/// Indices de provenance d'un élément (par son backend id).
pub async fn hints_of(page: &Page, backend_id: i64) -> Result<SourceHints> {
    let resolved = page
        .execute(ResolveNodeParams::builder().backend_node_id(BackendNodeId::new(backend_id)).build())
        .await
        .context("élément introuvable (a-t-il disparu ?)")?;
    let object_id = resolved.result.object.object_id.clone().context("objet JS introuvable")?;
    let r = page
        .execute(
            CallFunctionOnParams::builder()
                .function_declaration(SOURCE_FN)
                .object_id(object_id)
                .return_by_value(true)
                .build()
                .unwrap(),
        )
        .await?;
    let raw = r
        .result
        .result
        .value
        .and_then(|v| v.as_str().map(String::from))
        .context("pas de résultat")?;
    let mut h: SourceHints = serde_json::from_str(&raw)?;
    // en production les noms sont minifiés (Te, Yl…) : inutilisables pour chercher dans le code
    h.comps.retain(|c| c.chars().count() >= 4);
    Ok(h)
}

/// Chemin de fichier d'une position React rendu relatif à la racine du projet.
pub fn relative_to(root: &str, file: &str) -> String {
    let norm = |s: &str| s.replace('\\', "/");
    let (r, f) = (norm(root).trim_end_matches('/').to_lowercase(), norm(file));
    let fl = f.to_lowercase();
    if let Some(rest) = fl.strip_prefix(&r) {
        return f[f.len() - rest.len()..].trim_start_matches('/').to_string();
    }
    // chemins servis par Vite : /src/pages/Foo.tsx ou /@fs/C:/…
    if let Some(i) = f.find("/src/") {
        return f[i + 1..].to_string();
    }
    f.trim_start_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chemins_relatifs() {
        assert_eq!(relative_to("C:\\Users\\x\\Asso", "C:/Users/x/Asso/src/pages/A.tsx"), "src/pages/A.tsx");
        assert_eq!(relative_to("C:/a", "/src/components/B.tsx"), "src/components/B.tsx");
        assert_eq!(relative_to("C:/a", "/@fs/D:/zzz/src/c/D.tsx"), "src/c/D.tsx");
    }
}
