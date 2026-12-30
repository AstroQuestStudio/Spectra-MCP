//! Murs anti-bot : la page reçue est-elle le contenu demandé, ou un contrôle qui le remplace ?
//!
//! Sans cela, un agent prend « Just a moment… » pour la page, résume un refus ou recharge en boucle (ce qui
//! aggrave le blocage). Spectra NOMME le mur et les issues légitimes ; il ne résout pas les CAPTCHA.

use chromiumoxide::page::Page;
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Contrôle automatique du navigateur, qui se lève parfois seul en quelques secondes.
    Challenge,
    /// Épreuve destinée à un humain.
    Captcha,
    /// Refus net.
    Block,
    /// Trop de requêtes.
    RateLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Wall {
    pub vendor: &'static str,
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Secondes à attendre, si le site le dit (`Retry-After`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_s: Option<u64>,
}

/// Ce qu'on sait de la page ; noms d'en-têtes en minuscules.
#[derive(Debug, Default, Clone)]
pub struct Evidence {
    pub status: Option<u16>,
    pub headers: HashMap<String, String>,
    pub probe: Probe,
}

#[derive(Debug, Default, Clone, serde::Deserialize)]
#[serde(default)]
pub struct Probe {
    title: String,
    /// Début du texte visible.
    text: String,
    /// Longueur totale du texte visible.
    len: usize,
    /// Adresses des iframes et scripts.
    urls: Vec<String>,
    /// Présence de l'épreuve HUMAN (`#px-captcha`).
    px: bool,
    /// Champs de saisie visibles : un formulaire avec CAPTCHA est une vraie page.
    fields: usize,
}

const PROBE_JS: &str = r#"(() => { const b = document.body, t = b ? b.innerText : ''; return {
 title: document.title || '', text: t.slice(0, 1500), len: t.length,
 urls: [...document.querySelectorAll('iframe[src],script[src]')].slice(0, 40).map((e) => e.src.slice(0, 200)),
 px: !!document.querySelector('#px-captcha'),
 fields: [...document.querySelectorAll('input:not([type=hidden]),textarea,select')].filter((e) => e.offsetParent).length }; })()"#;

pub fn classify(e: &Evidence) -> Option<Wall> {
    let header = |k: &str| e.headers.get(k).map(|v| v.to_ascii_lowercase());
    let p = &e.probe;
    let status = e.status.unwrap_or(0);
    let refused = status >= 400;
    let server = header("server").unwrap_or_default();
    let loads = |needle: &str| p.urls.iter().any(|u| u.contains(needle));
    let wall = |vendor, kind| Some(Wall { vendor, kind, status: e.status, retry_after_s: header("retry-after").and_then(|v| v.trim().parse().ok()) });

    // 1. Signaux documentés par les éditeurs : en-têtes explicites.
    if header("cf-mitigated").as_deref() == Some("challenge") {
        return wall("Cloudflare", Kind::Challenge);
    }
    match header("x-amzn-waf-action").as_deref() {
        Some("captcha") => return wall("AWS WAF", Kind::Captcha),
        Some("challenge") => return wall("AWS WAF", Kind::Challenge),
        _ => {}
    }
    // 2. Refus d'un éditeur reconnaissable. Un en-tête seul ne suffit jamais : il est aussi présent sur les
    //    pages servies normalement.
    if loads("captcha-delivery.com") && (refused || p.len < 400) {
        return wall("DataDome", Kind::Captcha);
    }
    if refused && e.headers.contains_key("x-datadome") {
        return wall("DataDome", Kind::Block);
    }
    if p.px {
        return wall("HUMAN", Kind::Captcha);
    }
    if refused && (server.contains("akamaighost") || p.text.contains("errors.edgesuite.net")) && p.text.contains("Access Denied") {
        return wall("Akamai", Kind::Block);
    }
    if p.text.contains("Incapsula incident ID") {
        return wall("Imperva", Kind::Block);
    }
    if loads("_Incapsula_Resource") && p.len < 400 {
        return wall("Imperva", Kind::Challenge);
    }
    if refused && server == "cloudflare" {
        if p.title.starts_with("Just a moment") {
            return wall("Cloudflare", Kind::Challenge);
        }
        if status == 403 && (p.text.contains("you have been blocked") || p.text.contains("Cloudflare Ray ID")) {
            return wall("Cloudflare", Kind::Block);
        }
    }
    // 3. Cas généraux.
    if status == 429 {
        return wall("site", Kind::RateLimit);
    }
    let widget = loads("hcaptcha.com") || loads("/recaptcha/") || loads("challenges.cloudflare.com/turnstile");
    if widget && p.fields == 0 && (refused || p.len < 200) {
        return wall("site", Kind::Captcha);
    }
    None
}

impl Wall {
    /// Une ligne pour l'agent : ce que c'est, et les seules issues qui mènent quelque part.
    pub fn advice(&self, signed: bool) -> String {
        let status = self.status.map(|s| format!(", HTTP {s}")).unwrap_or_default();
        let (what, todo) = match self.kind {
            Kind::Challenge => ("contrôle automatique", "attends quelques secondes (browser_wait_for) sans recharger ; s'il reste, passe la main à l'utilisateur"),
            Kind::Captcha => ("épreuve pour humain", "ne la résous pas : demande à l'utilisateur de la passer dans la fenêtre Chrome (headless=false)"),
            Kind::Block => ("accès refusé", "n'insiste pas : cherche une API ou un export officiel, ou demande l'accès au site"),
            Kind::RateLimit => ("trop de requêtes", "arrête et réessaie plus tard"),
        };
        let wait = self.retry_after_s.map(|s| format!(" (délai demandé : {s} s)")).unwrap_or_default();
        let id = if signed || self.kind == Kind::RateLimit { "" } else { ". Site qui accepte les agents déclarés : identité signée possible (docs/IDENTITY.md)" };
        format!("🧱 ce n'est PAS la page demandée : {what} {}{status}. À faire : {todo}{wait}{id}", self.vendor)
    }
}

/// Examine la page courante.
pub async fn detect(page: &Page) -> Option<Wall> {
    let fut = async {
        let probe: Probe = page.evaluate(PROBE_JS).await.ok()?.into_value().ok()?;
        let url = page.url().await.ok().flatten()?;
        let buf = crate::observers::network_buffer_for(page).await?;
        let doc = buf.lock().await.document_response(&url);
        let (status, headers) = doc.unwrap_or_default();
        classify(&Evidence { status, headers, probe })
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), fut).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(status: u16, headers: &[(&str, &str)], probe: Probe) -> Evidence {
        Evidence { status: Some(status), headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), probe }
    }
    fn page(title: &str, text: &str, urls: &[&str]) -> Probe {
        Probe { title: title.into(), text: text.into(), len: text.len(), urls: urls.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }
    fn found(e: &Evidence) -> Option<(&'static str, Kind)> {
        classify(e).map(|w| (w.vendor, w.kind))
    }

    #[test]
    fn known_walls() {
        assert_eq!(found(&ev(403, &[("cf-mitigated", "challenge")], page("Just a moment...", "", &[]))), Some(("Cloudflare", Kind::Challenge)));
        assert_eq!(found(&ev(405, &[("x-amzn-waf-action", "captcha")], page("", "", &[]))), Some(("AWS WAF", Kind::Captcha)));
        assert_eq!(found(&ev(202, &[("x-amzn-waf-action", "challenge")], page("", "", &[]))), Some(("AWS WAF", Kind::Challenge)));
        assert_eq!(found(&ev(403, &[("x-datadome", "protected")], page("", "", &["https://geo.captcha-delivery.com/captcha/"]))), Some(("DataDome", Kind::Captcha)));
        assert_eq!(found(&ev(403, &[("server", "AkamaiGHost")], page("Access Denied", "Access Denied\nReference #18", &[]))), Some(("Akamai", Kind::Block)));
        assert_eq!(found(&ev(403, &[("server", "cloudflare")], page("Attention Required!", "Sorry, you have been blocked", &[]))), Some(("Cloudflare", Kind::Block)));
        assert_eq!(found(&ev(200, &[], page("", "", &["https://www.google.com/recaptcha/api2/anchor"]))), Some(("site", Kind::Captcha)));
        let w = classify(&ev(429, &[("retry-after", "30")], page("", "", &[]))).unwrap();
        assert_eq!((w.kind, w.retry_after_s), (Kind::RateLimit, Some(30)));
    }

    /// Un faux positif détourne l'agent d'une page valide : plus grave qu'un mur manqué.
    #[test]
    fn ordinary_pages_are_not_walls() {
        let article = "Un long article qui parle de captcha. ".repeat(40);
        assert_eq!(found(&ev(200, &[("server", "cloudflare")], page("Blog", &article, &["https://challenges.cloudflare.com/turnstile/v0/api.js"]))), None);
        assert_eq!(found(&ev(200, &[("x-datadome", "protected")], page("Boutique", &article, &[]))), None);
        assert_eq!(found(&ev(404, &[("server", "cloudflare")], page("Introuvable", "404", &[]))), None);
        assert_eq!(found(&ev(403, &[("server", "nginx")], page("403", "Forbidden", &[]))), None);
        let mut login = page("Connexion", "Se connecter", &["https://js.hcaptcha.com/1/api.js"]);
        login.fields = 2;
        assert_eq!(found(&ev(200, &[], login)), None);
    }
}
