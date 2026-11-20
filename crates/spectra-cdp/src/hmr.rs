//! Attente du rechargement à chaud (HMR) après une édition de code.
//!
//! Le serveur de développement (Vite surtout, webpack en repli) prévient la page par un WebSocket :
//! `{"type":"update","updates":[{"path":"/src/App.tsx",…}]}`, `{"type":"full-reload"}`,
//! `{"type":"error","err":{…,"loc":{"file","line","column"}}}`. On écoute ces trames (`Network.webSocketFrameReceived`),
//! on les range dans un petit journal par page, et `browser_hmr` attend la prochaine trame NON CONSOMMÉE :
//! l'agent édite le fichier, puis appelle l'outil, même si la trame est arrivée un instant avant l'appel.

use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HmrEvent {
    pub ts: u64,
    /// update | full-reload | error | prune
    pub kind: String,
    /// Modules touchés (`/src/App.tsx`), vide pour un rechargement complet.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Message d'erreur de compilation (kind = error).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// `fichier:ligne:colonne` de l'erreur, si le serveur le dit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip)]
    pub consumed: bool,
}

#[derive(Debug)]
pub struct HmrBuffer {
    events: VecDeque<HmrEvent>,
    tx: watch::Sender<u64>,
    seen_socket: bool,
}

pub type SharedHmr = Arc<StdMutex<HmrBuffer>>;

pub fn new_shared() -> SharedHmr {
    Arc::new(StdMutex::new(HmrBuffer { events: VecDeque::new(), tx: watch::channel(0).0, seen_socket: false }))
}

const CAP: usize = 40;

/// Lit une trame de WebSocket ; `Some(événement)` si c'est un message HMR connu.
pub fn parse_frame(payload: &str, ts: u64) -> Option<HmrEvent> {
    if payload.len() > 200_000 || !payload.starts_with('{') {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(payload).ok()?;
    let t = v.get("type")?.as_str()?;
    let mk = |kind: &str, paths: Vec<String>, message: Option<String>, location: Option<String>| HmrEvent { ts, kind: kind.into(), paths, message, location, consumed: false };
    match t {
        "update" => {
            let paths: Vec<String> = v
                .get("updates")
                .and_then(|u| u.as_array())
                .map(|a| a.iter().filter_map(|u| u.get("path").or_else(|| u.get("acceptedPath")).and_then(|p| p.as_str()).map(str::to_string)).collect())
                .unwrap_or_default();
            Some(mk("update", paths, None, None))
        }
        "full-reload" => Some(mk("full-reload", v.get("path").and_then(|p| p.as_str()).filter(|p| *p != "*").map(|p| vec![p.to_string()]).unwrap_or_default(), None, None)),
        "prune" => Some(mk("prune", v.get("paths").and_then(|p| p.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(), None, None)),
        "error" => {
            let err = v.get("err")?;
            let message = err.get("message").and_then(|m| m.as_str()).map(|m| m.chars().take(600).collect::<String>());
            let location = err.get("loc").and_then(|l| {
                let file = l.get("file").and_then(|f| f.as_str()).or_else(|| err.get("id").and_then(|i| i.as_str()))?;
                Some(format!("{}:{}:{}", file, l.get("line").and_then(|x| x.as_u64()).unwrap_or(0), l.get("column").and_then(|x| x.as_u64()).unwrap_or(0)))
            });
            Some(mk("error", Vec::new(), message, location))
        }
        // webpack-dev-server
        "content-changed" => Some(mk("full-reload", Vec::new(), None, None)),
        "ok" | "hash" => Some(mk("update", Vec::new(), None, None)),
        _ => None,
    }
}

/// Message d'accueil du serveur de développement (`{"type":"connected"}`) : prouve qu'il y a un HMR sur cette page.
pub fn is_hello(payload: &str) -> bool {
    payload.len() < 200 && payload.starts_with('{') && serde_json::from_str::<serde_json::Value>(payload).ok().and_then(|v| v.get("type").and_then(|t| t.as_str()).map(|t| t == "connected")).unwrap_or(false)
}

impl HmrBuffer {
    /// Un serveur HMR a été vu sur cette page (sans événement).
    pub fn mark_socket(&mut self) {
        self.seen_socket = true;
    }

    pub fn push(&mut self, e: HmrEvent) {
        self.seen_socket = true;
        if self.events.len() >= CAP {
            self.events.pop_front();
        }
        self.events.push_back(e);
        let n = *self.tx.borrow() + 1;
        self.tx.send_replace(n);
    }

    /// Une trame HMR a-t-elle déjà été vue sur cette page ?
    pub fn has_socket(&self) -> bool {
        self.seen_socket
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Événements à rendre : ceux postérieurs à `since_ts` si donné, sinon ceux non consommés.
    fn take(&mut self, since_ts: Option<u64>) -> Vec<HmrEvent> {
        let out: Vec<HmrEvent> = self
            .events
            .iter()
            .filter(|e| match since_ts {
                Some(s) => e.ts >= s,
                None => !e.consumed,
            })
            .cloned()
            .collect();
        if !out.is_empty() {
            for e in self.events.iter_mut() {
                e.consumed = true;
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HmrOutcome {
    pub schema: &'static str,
    /// update | full-reload | error | timeout | no-hmr
    pub result: String,
    pub waited_ms: u64,
    pub events: Vec<HmrEvent>,
}

/// Attend un événement HMR (voir l'en-tête). `no-hmr` = aucune trame vue sur cette page et rien reçu avant le délai.
pub async fn wait(buf: &SharedHmr, since_ts: Option<u64>, timeout: Duration) -> HmrOutcome {
    let start = std::time::Instant::now();
    let mut rx = buf.lock().expect("journal HMR").tx.subscribe();
    loop {
        let got = buf.lock().expect("journal HMR").take(since_ts);
        if !got.is_empty() {
            return HmrOutcome { schema: "spectra.hmr/1", result: summarize(&got), waited_ms: start.elapsed().as_millis() as u64, events: got };
        }
        let left = timeout.saturating_sub(start.elapsed());
        if left.is_zero() {
            let seen = buf.lock().expect("journal HMR").has_socket();
            return HmrOutcome {
                schema: "spectra.hmr/1",
                result: if seen { "timeout" } else { "no-hmr" }.into(),
                waited_ms: start.elapsed().as_millis() as u64,
                events: Vec::new(),
            };
        }
        if tokio::time::timeout(left, rx.changed()).await.is_err() {
            continue; // la boucle rend le délai dépassé
        }
    }
}

/// error > full-reload > update.
fn summarize(events: &[HmrEvent]) -> String {
    if events.iter().any(|e| e.kind == "error") {
        "error".into()
    } else if events.iter().any(|e| e.kind == "full-reload") {
        "full-reload".into()
    } else {
        "update".into()
    }
}

// ─────────── registre par page (comme les journaux console/réseau) ───────────

fn registry() -> &'static StdMutex<HashMap<String, SharedHmr>> {
    static R: std::sync::OnceLock<StdMutex<HashMap<String, SharedHmr>>> = std::sync::OnceLock::new();
    R.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub fn buffer_for(target: &str) -> SharedHmr {
    let mut m = registry().lock().expect("registre HMR");
    m.entry(target.to_string()).or_insert_with(new_shared).clone()
}

pub fn forget(target: &str) {
    if let Ok(mut m) = registry().lock() {
        m.remove(target);
    }
}

pub fn tracked_pages() -> usize {
    registry().lock().map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trames_vite() {
        let u = parse_frame(r#"{"type":"update","updates":[{"type":"js-update","path":"/src/App.tsx","acceptedPath":"/src/App.tsx","timestamp":1}]}"#, 5).unwrap();
        assert_eq!(u.kind, "update");
        assert_eq!(u.paths, vec!["/src/App.tsx"]);
        let f = parse_frame(r#"{"type":"full-reload","path":"*"}"#, 6).unwrap();
        assert_eq!(f.kind, "full-reload");
        assert!(f.paths.is_empty());
        let e = parse_frame(r#"{"type":"error","err":{"message":"Unexpected token","id":"/src/A.tsx","loc":{"file":"/src/A.tsx","line":12,"column":3}}}"#, 7).unwrap();
        assert_eq!(e.kind, "error");
        assert_eq!(e.location.as_deref(), Some("/src/A.tsx:12:3"));
        assert!(parse_frame(r#"{"type":"connected"}"#, 1).is_none());
        assert!(parse_frame("ping", 1).is_none());
        assert!(parse_frame(r#"{"nope":1}"#, 1).is_none());
    }

    #[tokio::test]
    async fn attend_puis_consomme() {
        let b = new_shared();
        // trame arrivée AVANT l'appel : rendue tout de suite, une seule fois
        b.lock().unwrap().push(parse_frame(r#"{"type":"update","updates":[{"path":"/a.tsx"}]}"#, 1).unwrap());
        let r = wait(&b, None, Duration::from_millis(300)).await;
        assert_eq!(r.result, "update");
        assert_eq!(r.events.len(), 1);
        let r2 = wait(&b, None, Duration::from_millis(120)).await;
        assert_eq!(r2.result, "timeout", "déjà consommée, une page avec HMR → timeout");
        // trame arrivée PENDANT l'attente
        let b2 = b.clone();
        let h = tokio::spawn(async move { wait(&b2, None, Duration::from_secs(3)).await });
        tokio::time::sleep(Duration::from_millis(60)).await;
        b.lock().unwrap().push(parse_frame(r#"{"type":"full-reload"}"#, 2).unwrap());
        let r3 = h.await.unwrap();
        assert_eq!(r3.result, "full-reload");
    }

    #[tokio::test]
    async fn sans_hmr() {
        let b = new_shared();
        let r = wait(&b, None, Duration::from_millis(80)).await;
        assert_eq!(r.result, "no-hmr");
    }

    #[test]
    fn accueil_du_serveur() {
        assert!(is_hello(r#"{"type":"connected"}"#));
        assert!(!is_hello(r#"{"type":"update","updates":[]}"#));
        assert!(!is_hello("connected"));
        let b = new_shared();
        assert!(!b.lock().unwrap().has_socket());
        b.lock().unwrap().mark_socket();
        assert!(b.lock().unwrap().has_socket());
    }

    #[test]
    fn erreur_prime_sur_update() {
        let evs = vec![parse_frame(r#"{"type":"update","updates":[]}"#, 1).unwrap(), parse_frame(r#"{"type":"error","err":{"message":"x"}}"#, 2).unwrap()];
        assert_eq!(summarize(&evs), "error");
    }

    #[test]
    fn registre_oublie() {
        let a = buffer_for("T-hmr-1");
        a.lock().unwrap().push(parse_frame(r#"{"type":"full-reload"}"#, 1).unwrap());
        forget("T-hmr-1");
        assert!(buffer_for("T-hmr-1").lock().unwrap().is_empty());
        forget("T-hmr-1");
    }
}
