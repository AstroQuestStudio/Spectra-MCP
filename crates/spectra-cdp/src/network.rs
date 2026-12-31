use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

#[derive(Debug, Clone, Serialize)]
pub struct RequestRecord {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub status: Option<u16>,
    pub domain: String,
    pub status_text: Option<String>,
    pub failed_reason: Option<String>,
    /// Connexions longue-durée (WebSocket, EventSource) qui ne se
    /// "terminent" jamais — exclues du calcul de network-idle, sinon un
    /// simple HMR de dev server (Vite/webpack) empêche toute détection
    /// de calme réseau.
    pub long_lived: bool,
    /// Headers HTTP de la requête et de la réponse — documentés depuis
    /// longtemps ("détail complet d'une requête (headers, statut)") mais
    /// jamais réellement capturés jusqu'ici : `Request.headers` et
    /// `Response.headers` (CDP) étaient déjà disponibles dans les événements
    /// écoutés (`observers.rs`), simplement jetés au lieu d'être stockés.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_headers: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<serde_json::Value>,
    /// Nature de la ressource (Document, XHR, Fetch, Script…), telle que Chrome la rapporte.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    /// Type MIME de la réponse.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Ordre d'arrivée (jamais réutilisé) : sert de repère « depuis tout à l'heure ».
    #[serde(skip)]
    pub seq: u64,
    /// Corps entièrement reçu (`Network.loadingFinished`) : la page peut l'exploiter.
    #[serde(skip)]
    pub finished: bool,
    /// Document qui a émis la requête (`loaderId`).
    #[serde(skip)]
    pub loader: String,
    /// Cadre qui l'a émise.
    #[serde(skip)]
    pub frame: String,
}

/// Requête en échec, format stable (`spectra.proof/1`, `failed_requests`).
#[derive(Debug, Clone, Serialize)]
pub struct FailedRequest {
    pub request_id: String,
    pub url: String,
    pub method: String,
    /// Statut HTTP (≥ 400) ou absent pour un échec réseau.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Cause réseau (`net::ERR_…`) pour un échec sans réponse.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestGroup {
    pub domain: String,
    pub status_bucket: String,
    pub count: u32,
    pub ids: Vec<String>,
}

/// Buffer des requêtes réseau d'une page, groupées par domaine+statut au lieu
/// d'une liste plate — le détail complet (headers/body) n'est récupéré que sur
/// demande explicite via request_id, pour ne pas gonfler le contexte par défaut.
/// Capacité bornée (ring FIFO) pour ne jamais grossir indéfiniment.
#[derive(Debug, Default)]
pub struct NetworkBuffer {
    records: HashMap<String, RequestRecord>,
    order: Vec<String>,
    max_entries: usize,
    next_seq: u64,
    /// Adresses qui ont dépassé l'attente d'une action (long polling, flux) : plus attendues.
    slow: HashSet<String>,
}

pub type SharedNetworkBuffer = Arc<AsyncMutex<NetworkBuffer>>;

pub fn new_shared() -> SharedNetworkBuffer {
    Arc::new(AsyncMutex::new(NetworkBuffer::with_capacity(500)))
}

impl NetworkBuffer {
    pub fn with_capacity(max_entries: usize) -> Self {
        Self { records: HashMap::new(), order: Vec::new(), max_entries, next_seq: 0, slow: HashSet::new() }
    }

    pub fn record_request(
        &mut self,
        request_id: String,
        url: String,
        method: String,
        long_lived: bool,
        request_headers: serde_json::Value,
        resource_type: Option<String>,
        loader: String,
        frame: String,
    ) {
        let domain = extract_domain(&url);
        self.next_seq += 1;
        let seq = self.next_seq;
        let known = self.records.contains_key(&request_id);
        if self.order.len() >= self.max_entries.max(1) && !known {
            let oldest = self.order.remove(0);
            self.records.remove(&oldest);
        }
        self.records.insert(
            request_id.clone(),
            RequestRecord {
                request_id: request_id.clone(),
                url,
                method,
                status: None,
                domain,
                status_text: None,
                failed_reason: None,
                long_lived,
                request_headers: Some(request_headers),
                response_headers: None,
                resource_type,
                mime: None,
                seq,
                finished: false,
                loader,
                frame,
            },
        );
        // une redirection réutilise l'identifiant : le compter deux fois évincerait la requête trop tôt
        if !known {
            self.order.push(request_id);
        }
    }

    /// Nombre de requêtes encore "en vol" (pas de statut/échec), en excluant
    /// les connexions longue-durée (WebSocket/EventSource) qui ne se
    /// terminent jamais — c'est ce que `wait_network_idle` interroge.
    pub fn pending_count(&self) -> u32 {
        self.records
            .values()
            .filter(|r| !r.long_lived && r.status.is_none() && r.failed_reason.is_none())
            .count() as u32
    }

    pub fn record_response(
        &mut self,
        request_id: &str,
        status: u16,
        status_text: String,
        response_headers: serde_json::Value,
        mime: Option<String>,
    ) {
        if let Some(r) = self.records.get_mut(request_id) {
            r.mime = mime;
            r.status = Some(status);
            r.status_text = Some(status_text);
            r.response_headers = Some(response_headers);
        }
    }

    /// Statut et en-têtes (noms en minuscules) du dernier document reçu à cette adresse, fragment ignoré.
    pub fn document_response(&self, url: &str) -> Option<(Option<u16>, HashMap<String, String>)> {
        let bare = |u: &str| u.split('#').next().unwrap_or_default().to_string();
        let r = self
            .records
            .values()
            .filter(|r| r.resource_type.as_deref() == Some("Document") && bare(&r.url) == bare(url))
            .max_by_key(|r| r.seq)?;
        let headers = r
            .response_headers
            .as_ref()
            .and_then(|h| h.as_object())
            .map(|o| o.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.as_str().unwrap_or_default().to_string())).collect())
            .unwrap_or_default();
        Some((r.status, headers))
    }

    pub fn record_failure(&mut self, request_id: &str, reason: String) {
        if let Some(r) = self.records.get_mut(request_id) {
            r.failed_reason = Some(reason);
        }
    }

    pub fn record_finished(&mut self, request_id: &str) {
        if let Some(r) = self.records.get_mut(request_id) {
            r.finished = true;
        }
    }

    /// Le document `loader` remplace la page : ce que l'ancienne attendait n'aura parfois jamais de fin
    /// annoncée. L'ordre d'arrivée ne suffit pas, l'ancienne page émet encore pendant la navigation.
    pub fn abandon_others(&mut self, loader: &str) {
        for r in self.records.values_mut().filter(|r| r.loader != loader) {
            r.finished = true;
        }
    }

    /// Le cadre a quitté la page (retiré, ou passé dans son propre processus) : la fin de ses requêtes ne sera
    /// plus jamais annoncée ici.
    pub fn abandon_frame(&mut self, frame: &str) {
        for r in self.records.values_mut().filter(|r| r.frame == frame) {
            r.finished = true;
        }
    }

    /// Requêtes parties depuis `mark` et pas encore terminées, qui peuvent changer la page (données, code,
    /// document) : ni images, ni balises de mesure, ni flux ouverts.
    pub fn causal_pending_since(&self, mark: u64) -> Vec<RequestRecord> {
        self.sorted(|r| r.seq > mark && is_causal(r) && !r.long_lived && !r.finished && r.failed_reason.is_none() && !is_stream(r))
    }

    /// Échecs utiles à l'agent depuis `mark` (hors annulations et blocages volontaires).
    pub fn causal_failures_since(&self, mark: u64) -> Vec<RequestRecord> {
        self.sorted(|r| {
            let broken = r.status.is_some_and(|s| s >= 400) || r.failed_reason.as_deref().is_some_and(|f| !f.contains("ERR_ABORTED") && !f.contains("ERR_BLOCKED_BY_CLIENT"));
            r.seq > mark && is_causal(r) && broken
        })
    }

    /// Nombre de requêtes que la fin d'une action doit encore attendre.
    pub fn awaited_since(&self, mark: u64) -> usize {
        self.causal_pending_since(mark).iter().filter(|r| !self.slow.contains(&endpoint(r))).count()
    }

    /// Le plafond est atteint : ces adresses ne seront plus attendues.
    pub fn learn_slow(&mut self, mark: u64) {
        for r in self.causal_pending_since(mark) {
            if self.slow.len() < 200 {
                self.slow.insert(endpoint(&r));
            }
        }
    }

    fn sorted(&self, keep: impl Fn(&RequestRecord) -> bool) -> Vec<RequestRecord> {
        let mut v: Vec<RequestRecord> = self.records.values().filter(|r| keep(r)).cloned().collect();
        v.sort_by_key(|r| r.seq);
        v
    }

    /// Repère : les erreurs « depuis ce repère » sont celles survenues après.
    pub fn mark(&self) -> u64 {
        self.next_seq
    }

    /// Requêtes en erreur (HTTP ≥ 400 ou échec réseau) arrivées après `mark`, hors
    /// annulations normales (navigation) et connexions longue durée.
    pub fn errors_since(&self, mark: u64) -> Vec<(Option<u16>, String, String)> {
        let mut v: Vec<&RequestRecord> = self
            .records
            .values()
            .filter(|r| r.seq > mark && !r.long_lived)
            .filter(|r| r.status.map_or(false, |s| s >= 400) || r.failed_reason.as_deref().map_or(false, |f| !f.contains("ERR_ABORTED")))
            .collect();
        v.sort_by_key(|r| r.seq);
        v.into_iter().map(|r| (r.status, r.method.clone(), r.url.clone())).collect()
    }

    /// Documents (navigations, iframes) demandés depuis `mark` : (url, statut).
    pub fn documents_since(&self, mark: u64) -> Vec<(String, Option<u16>)> {
        let mut v: Vec<&RequestRecord> = self.records.values().filter(|r| r.seq > mark && r.resource_type.as_deref() == Some("Document")).collect();
        v.sort_by_key(|r| r.seq);
        v.into_iter().map(|r| (r.url.clone(), r.status)).collect()
    }

    /// Réponses JSON de fetch/XHR depuis `mark` : (request_id, url, statut, mime).
    pub fn json_since(&self, mark: u64) -> Vec<(String, String, u16, String)> {
        let mut v: Vec<&RequestRecord> = self
            .records
            .values()
            .filter(|r| r.seq > mark && matches!(r.resource_type.as_deref(), Some("XHR") | Some("Fetch")))
            .filter(|r| r.mime.as_deref().is_some_and(|m| m.contains("json")))
            .filter(|r| r.status.is_some_and(|s| (200..400).contains(&s)))
            .collect();
        v.sort_by_key(|r| r.seq);
        v.into_iter().map(|r| (r.request_id.clone(), r.url.clone(), r.status.unwrap_or(0), r.mime.clone().unwrap_or_default())).collect()
    }

    /// Comme `errors_since`, avec le détail structuré (identifiant, cause).
    pub fn failed_since(&self, mark: u64) -> Vec<FailedRequest> {
        let mut v: Vec<&RequestRecord> = self
            .records
            .values()
            .filter(|r| r.seq > mark && !r.long_lived)
            .filter(|r| r.status.map_or(false, |s| s >= 400) || r.failed_reason.as_deref().map_or(false, |f| !f.contains("ERR_ABORTED")))
            .collect();
        v.sort_by_key(|r| r.seq);
        v.into_iter()
            .map(|r| FailedRequest {
                request_id: r.request_id.clone(),
                url: r.url.clone(),
                method: r.method.clone(),
                status: r.status.filter(|s| *s >= 400),
                failure: r.failed_reason.clone(),
            })
            .collect()
    }

    pub fn get(&self, request_id: &str) -> Option<&RequestRecord> {
        self.records.get(request_id)
    }

    pub fn grouped(&self, status_filter: StatusFilter) -> Vec<RequestGroup> {
        let mut groups: HashMap<(String, String), Vec<String>> = HashMap::new();
        for id in &self.order {
            let Some(r) = self.records.get(id) else { continue };
            let bucket = status_bucket(r.status);
            if !status_filter.matches(r.status) {
                continue;
            }
            groups
                .entry((r.domain.clone(), bucket))
                .or_default()
                .push(r.request_id.clone());
        }
        groups
            .into_iter()
            .map(|((domain, status_bucket), ids)| RequestGroup {
                domain,
                status_bucket,
                count: ids.len() as u32,
                ids,
            })
            .collect()
    }
}

fn is_causal(r: &RequestRecord) -> bool {
    r.resource_type.as_deref().is_some_and(|t| ["document", "xhr", "fetch", "script"].iter().any(|k| t.eq_ignore_ascii_case(k)))
}

fn is_stream(r: &RequestRecord) -> bool {
    r.mime.as_deref() == Some("text/event-stream")
}

fn endpoint(r: &RequestRecord) -> String {
    format!("{} {}{}", r.method, r.domain, crate::effects::path_of(&r.url))
}

#[derive(Debug, Clone, Copy)]
pub enum StatusFilter {
    All,
    ClientError,
    ServerError,
}

impl StatusFilter {
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("4xx") => StatusFilter::ClientError,
            Some("5xx") => StatusFilter::ServerError,
            _ => StatusFilter::All,
        }
    }

    fn matches(&self, status: Option<u16>) -> bool {
        match (self, status) {
            (StatusFilter::All, _) => true,
            (StatusFilter::ClientError, Some(s)) => (400..500).contains(&s),
            (StatusFilter::ServerError, Some(s)) => (500..600).contains(&s),
            _ => false,
        }
    }
}

fn status_bucket(status: Option<u16>) -> String {
    match status {
        None => "pending".to_string(),
        Some(s) if s < 300 => "2xx".to_string(),
        Some(s) if s < 400 => "3xx".to_string(),
        Some(s) if s < 500 => "4xx".to_string(),
        Some(_) => "5xx".to_string(),
    }
}

fn extract_domain(url: &str) -> String {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or(url)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(b: &mut NetworkBuffer, id: &str, url: &str, kind: &str) {
        let loader = url.split('/').nth(2).unwrap_or_default().to_string();
        b.record_request(id.into(), url.into(), "GET".into(), false, serde_json::Value::Null, Some(kind.into()), loader, "principal".into());
    }

    #[test]
    fn un_cadre_parti_n_est_plus_attendu() {
        let mut b = NetworkBuffer::with_capacity(50);
        req(&mut b, "page", "https://a.fr/api", "XHR");
        b.record_request("cadre".into(), "https://tiers.fr/".into(), "GET".into(), false, serde_json::Value::Null, Some("Document".into()), "l".into(), "cadre".into());
        assert_eq!(b.awaited_since(0), 2);
        b.abandon_frame("cadre");
        assert_eq!(b.awaited_since(0), 1, "seul le cadre parti est oublié");
    }

    #[test]
    fn attend_ce_que_l_action_declenche_et_rien_d_autre() {
        let mut b = NetworkBuffer::with_capacity(50);
        req(&mut b, "avant", "https://a.fr/poll", "Fetch");
        let m = b.mark();
        assert_eq!(b.awaited_since(m), 0, "une requête d'avant l'action n'est pas attendue");
        req(&mut b, "img", "https://a.fr/i.png", "Image");
        req(&mut b, "ping", "https://a.fr/stat", "Ping");
        assert_eq!(b.awaited_since(m), 0);
        req(&mut b, "api", "https://a.fr/api", "XHR");
        b.record_response("api", 200, String::new(), serde_json::Value::Null, None);
        assert_eq!(b.awaited_since(m), 1, "les en-têtes ne suffisent pas : le corps n'est pas arrivé");
        b.record_finished("api");
        assert_eq!(b.awaited_since(m), 0);
        req(&mut b, "sse", "https://a.fr/flux", "Fetch");
        b.record_response("sse", 200, String::new(), serde_json::Value::Null, Some("text/event-stream".into()));
        assert_eq!(b.awaited_since(m), 0, "un flux ne se termine jamais");
    }

    #[test]
    fn une_adresse_lente_n_est_attendue_qu_une_fois() {
        let mut b = NetworkBuffer::with_capacity(50);
        req(&mut b, "1", "https://a.fr/attente?t=1", "Fetch");
        b.learn_slow(0);
        let m = b.mark();
        req(&mut b, "2", "https://a.fr/attente?t=2", "Fetch");
        assert_eq!(b.awaited_since(m), 0);
        assert_eq!(b.causal_pending_since(m).len(), 1, "mais elle reste signalée");
    }

    #[test]
    fn une_navigation_abandonne_les_requetes_de_la_page_quittee() {
        let mut b = NetworkBuffer::with_capacity(50);
        req(&mut b, "vieille", "https://a.fr/api", "Fetch");
        req(&mut b, "doc", "https://b.fr/", "Document");
        req(&mut b, "pendant", "https://a.fr/js", "Script");
        req(&mut b, "neuve", "https://b.fr/api", "Fetch");
        b.abandon_others("b.fr");
        let left: Vec<String> = b.causal_pending_since(0).into_iter().map(|r| r.request_id).collect();
        assert_eq!(left, ["doc", "neuve"]);
    }

    #[test]
    fn une_redirection_ne_compte_qu_une_fois() {
        let mut b = NetworkBuffer::with_capacity(2);
        req(&mut b, "r", "https://a.fr/1", "Document");
        req(&mut b, "r", "https://a.fr/2", "Document");
        req(&mut b, "x", "https://a.fr/3", "Fetch");
        assert!(b.get("r").is_some(), "évincée à tort");
    }
}
