use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsoleLevel {
    Error,
    Warning,
    Log,
}

impl ConsoleLevel {
    pub fn from_cdp(kind: &str) -> Self {
        match kind {
            "error" | "assert" => ConsoleLevel::Error,
            "warning" => ConsoleLevel::Warning,
            _ => ConsoleLevel::Log,
        }
    }
}

/// Un cadre de pile, format STABLE (schéma `spectra.console/1`, voir docs/FORMATS.md).
/// `line` et `column` sont à base 1 (comme l'affichent les outils de développement) ; pour une
/// bibliothèque de cartes sources à colonne base 0 (« source-map » de Mozilla : ligne base 1,
/// colonne base 0), passer `column - 1`. `url` est celle que Chrome a vue, sans transformation
/// (Vite : `http://localhost:8080/src/App.tsx?t=1700000000000`) : à Cortex de la rattacher au fichier.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct StackFrame {
    pub function: String,
    pub url: String,
    pub line: u32,
    pub column: u32,
}

/// Nature d'une entrée : appel `console.*`, exception non attrapée, promesse rejetée non gérée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Console,
    Exception,
    UnhandledRejection,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConsoleEntry {
    pub level: ConsoleLevel,
    pub kind: EntryKind,
    /// Message seul (sans la pile ni l'emplacement), tronqué à 2 000 caractères.
    pub text: String,
    pub count: u32,
    pub first_ts: u64,
    pub last_ts: u64,
    /// Emplacement du cadre le plus haut : `url:ligne:colonne` (base 1), absent s'il est inconnu.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Pile structurée, du plus récent au plus ancien (15 cadres au plus), absente si inconnue.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<StackFrame>,
}

/// Détails d'une entrée à l'enregistrement.
#[derive(Debug, Clone, Default)]
pub struct EntryExtra {
    pub kind: Option<EntryKind>,
    pub stack: Vec<StackFrame>,
}

pub const MAX_FRAMES: usize = 15;
pub const MAX_TEXT: usize = 2000;

/// Extrait les cadres d'une pile textuelle de Chrome (`    at fn (url:12:34)` ou `    at url:12:34`).
/// Les numéros du texte sont déjà à base 1.
pub fn parse_stack_text(text: &str) -> Vec<StackFrame> {
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        let Some(rest) = l.strip_prefix("at ") else { continue };
        let (func, loc) = match rest.rfind(" (") {
            Some(i) if rest.ends_with(')') => (rest[..i].trim().to_string(), rest[i + 2..rest.len() - 1].to_string()),
            _ => (String::new(), rest.to_string()),
        };
        let loc = loc.trim();
        let mut it = loc.rsplitn(3, ':');
        let (Some(c), Some(l2), Some(url)) = (it.next(), it.next(), it.next()) else { continue };
        let (Ok(column), Ok(line_no)) = (c.parse::<u32>(), l2.parse::<u32>()) else { continue };
        out.push(StackFrame { function: func, url: url.to_string(), line: line_no, column });
        if out.len() >= MAX_FRAMES {
            break;
        }
    }
    out
}

/// Message d'erreur sans sa pile textuelle (les lignes qui précèdent le premier « at … »).
pub fn message_without_stack(text: &str) -> String {
    let mut keep: Vec<&str> = Vec::new();
    for line in text.lines() {
        if line.trim_start().starts_with("at ") && !keep.is_empty() {
            break;
        }
        keep.push(line);
    }
    keep.join("\n").chars().take(MAX_TEXT).collect()
}

/// Buffer dédupliqué des messages console d'une page: agrège les occurrences
/// répétées (level+text identiques) plutôt que de renvoyer un flux brut —
/// évite de noyer le contexte de l'agent avec le même warning répété 500 fois.
/// Capacité bornée (ring FIFO) pour ne jamais grossir indéfiniment sur une
/// session longue.
#[derive(Debug, Default)]
pub struct ConsoleBuffer {
    entries: HashMap<(String, String), ConsoleEntry>,
    order: Vec<(String, String)>,
    max_distinct: usize,
}

pub type SharedConsoleBuffer = Arc<AsyncMutex<ConsoleBuffer>>;

pub fn new_shared() -> SharedConsoleBuffer {
    Arc::new(AsyncMutex::new(ConsoleBuffer::with_capacity(500)))
}

impl ConsoleBuffer {
    pub fn with_capacity(max_distinct: usize) -> Self {
        Self { entries: HashMap::new(), order: Vec::new(), max_distinct }
    }

    pub fn push(&mut self, kind: &str, text: String) {
        self.push_with(kind, text, EntryExtra::default());
    }

    pub fn push_with(&mut self, kind: &str, text: String, extra: EntryExtra) {
        let level = ConsoleLevel::from_cdp(kind);
        let text: String = if text.chars().count() > MAX_TEXT { text.chars().take(MAX_TEXT).collect() } else { text };
        let key = (format!("{level:?}"), text.clone());
        let now = now_ms();
        match self.entries.get_mut(&key) {
            Some(e) => {
                e.count += 1;
                e.last_ts = now;
            }
            None => {
                if self.order.len() >= self.max_distinct {
                    let oldest = self.order.remove(0);
                    self.entries.remove(&oldest);
                }
                let mut stack = extra.stack;
                stack.truncate(MAX_FRAMES);
                let location = stack.first().map(|f| format!("{}:{}:{}", f.url, f.line, f.column));
                self.entries.insert(
                    key.clone(),
                    ConsoleEntry {
                        level,
                        kind: extra.kind.unwrap_or(EntryKind::Console),
                        text,
                        count: 1,
                        first_ts: now,
                        last_ts: now,
                        location,
                        stack,
                    },
                );
                self.order.push(key);
            }
        }
    }

    pub fn messages(&self, level_filter: Option<ConsoleLevel>, since_ts: Option<u64>) -> Vec<ConsoleEntry> {
        self.order
            .iter()
            .filter_map(|k| self.entries.get(k))
            .filter(|e| level_filter.is_none_or(|lvl| e.level == lvl))
            .filter(|e| since_ts.is_none_or(|since| e.last_ts >= since))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pile_texte_chrome() {
        let t = "TypeError: x is undefined\n    at render (http://localhost:8080/src/App.tsx?t=1:42:17)\n    at http://localhost:8080/src/main.tsx:9:3\n    at async load (http://localhost:8080/a.js:1:2)";
        let f = parse_stack_text(t);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0], StackFrame { function: "render".into(), url: "http://localhost:8080/src/App.tsx?t=1".into(), line: 42, column: 17 });
        assert_eq!(f[1].function, "");
        assert_eq!(f[1].url, "http://localhost:8080/src/main.tsx");
        assert_eq!(f[2].function, "async load");
        assert_eq!(message_without_stack(t), "TypeError: x is undefined");
    }

    #[test]
    fn entree_json_stable() {
        let mut b = ConsoleBuffer::with_capacity(10);
        b.push_with(
            "error",
            "Boom".into(),
            EntryExtra { kind: Some(EntryKind::Exception), stack: vec![StackFrame { function: "f".into(), url: "http://h/a.js".into(), line: 3, column: 5 }] },
        );
        b.push("error", "Boom".into());
        let m = b.messages(None, None);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].count, 2);
        let v = serde_json::to_value(&m[0]).unwrap();
        assert_eq!(v["kind"], "exception");
        assert_eq!(v["location"], "http://h/a.js:3:5");
        assert_eq!(v["stack"][0]["function"], "f");
        assert_eq!(v["stack"][0]["line"], 3);
        b.push("log", "hello".into());
        let v2 = serde_json::to_value(&b.messages(None, None)[1]).unwrap();
        assert_eq!(v2["kind"], "console");
        assert!(v2.get("stack").is_none() && v2.get("location").is_none());
    }

    #[test]
    fn bornes() {
        let mut b = ConsoleBuffer::with_capacity(10);
        let frames: Vec<StackFrame> = (0..40).map(|i| StackFrame { function: String::new(), url: "u".into(), line: i, column: 1 }).collect();
        b.push_with("error", "x".repeat(5000), EntryExtra { kind: None, stack: frames });
        let e = &b.messages(None, None)[0];
        assert_eq!(e.text.chars().count(), MAX_TEXT);
        assert_eq!(e.stack.len(), MAX_FRAMES);
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
