//! Liste d'outils envoyée à l'agent : allégée, et réductible.
//!
//! Elle est relue par le modèle à chaque session. On en retire ce qui ne l'aide pas (`$schema`, `title`,
//! `format`, `null` des champs facultatifs), sans toucher aux descriptions ni à ce que le serveur accepte.
//!
//! `SPECTRA_TOOLS` restreint la liste : `core`, des noms (`core,browser_audit`), ou des retraits
//! (`-browser_evaluate`). Un outil retiré n'est ni listé ni appelable.

use rmcp::model::Tool;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

/// L'essentiel pour naviguer, lire et agir.
const CORE: &[&str] = &[
    "launch", "navigate", "snapshot", "find", "read", "click", "type", "fill_form", "select_option", "press", "scroll", "wait_for", "act_sequence",
    "tabs", "dialog", "screenshot", "sessions",
];

#[derive(Debug, Default)]
struct Filter {
    /// `None` : tous les outils.
    only: Option<HashSet<String>>,
    without: HashSet<String>,
}

impl Filter {
    fn parse(spec: &str) -> Self {
        let mut f = Filter::default();
        for item in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (minus, name) = match item.strip_prefix('-') {
                Some(n) => (true, n),
                None => (false, item),
            };
            let name = name.trim_start_matches("browser_");
            let names: Vec<String> = if name == "core" { CORE.iter().map(|s| s.to_string()).collect() } else { vec![name.to_string()] };
            if minus {
                f.without.extend(names);
            } else if name != "all" {
                f.only.get_or_insert_with(HashSet::new).extend(names);
            }
        }
        f
    }

    fn allows(&self, tool: &str) -> bool {
        let n = tool.trim_start_matches("browser_");
        !self.without.contains(n) && self.only.as_ref().is_none_or(|o| o.contains(n))
    }
}

fn filter() -> &'static Filter {
    static F: OnceLock<Filter> = OnceLock::new();
    F.get_or_init(|| Filter::parse(&std::env::var("SPECTRA_TOOLS").unwrap_or_default()))
}

pub fn enabled(tool: &str) -> bool {
    filter().allows(tool)
}

pub fn listed(tools: Vec<Tool>) -> Vec<Tool> {
    let known: HashSet<String> = tools.iter().map(|t| t.name.trim_start_matches("browser_").to_string()).collect();
    let f = filter();
    for n in f.only.iter().flatten().chain(&f.without).filter(|n| !known.contains(*n)) {
        eprintln!("[spectra] SPECTRA_TOOLS : outil inconnu « {n} »");
    }
    tools
        .into_iter()
        .filter(|t| f.allows(&t.name))
        .map(|mut t| {
            t.input_schema = Arc::new(slim(&t.input_schema));
            t
        })
        .collect()
}

/// Schéma sans ce qui n'informe pas le modèle. Les clés de `properties` sont des noms de paramètres : un
/// paramètre appelé `title` ou `format` est conservé.
fn slim(schema: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in schema {
        let v = match (k.as_str(), v) {
            ("$schema" | "title" | "format", Value::String(_)) => continue,
            ("properties" | "$defs" | "definitions", Value::Object(m)) => Value::Object(m.iter().map(|(n, s)| (n.clone(), slim_value(s))).collect()),
            ("type", Value::Array(types)) => {
                let kept: Vec<Value> = types.iter().filter(|t| *t != "null").cloned().collect();
                if let [one] = kept.as_slice() { one.clone() } else { Value::Array(kept) }
            }
            ("enum" | "const" | "default" | "required" | "examples", v) => v.clone(),
            (_, v) => slim_value(v),
        };
        out.insert(k.clone(), v);
    }
    out
}

fn slim_value(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(slim(m)),
        Value::Array(a) => Value::Array(a.iter().map(slim_value).collect()),
        v => v.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn allege_sans_perdre_un_parametre() {
        let s = json!({
            "$schema": "x", "title": "P", "type": "object", "required": ["title"],
            "properties": { "title": { "type": "string", "description": "d" }, "format": { "type": ["string", "null"] },
                            "n": { "type": ["integer", "null"], "format": "uint32", "minimum": 0 } }
        });
        let out = Value::Object(slim(s.as_object().unwrap()));
        assert_eq!(out, json!({
            "type": "object", "required": ["title"],
            "properties": { "title": { "type": "string", "description": "d" }, "format": { "type": "string" }, "n": { "type": "integer", "minimum": 0 } }
        }));
    }

    #[test]
    fn filtre() {
        let on = |spec: &str, t: &str| Filter::parse(spec).allows(t);
        assert!(on("", "browser_audit") && on("all", "browser_audit"));
        assert!(on("core", "browser_click") && !on("core", "browser_audit"));
        assert!(on("core,browser_audit", "browser_audit"));
        assert!(!on("-evaluate", "browser_evaluate") && on("-evaluate", "browser_click"));
        assert!(!on("core,-screenshot", "browser_screenshot"));
    }
}
