//! Politique réseau (anti-SSRF) : qu'est-ce que Chrome, piloté par un agent, a le droit d'ouvrir ?
//!
//! Refusé PAR DÉFAUT : schémas autres que http(s) (`file:`, `data:`, `javascript:`, `chrome:`, `ftp:`…),
//! boucle locale (127/8, ::1, `localhost`, `*.localhost`), réseaux privés (10/8, 172.16/12, 192.168/16,
//! 100.64/10, fc00::/7, fe80::/10), lien local et métadonnées cloud (169.254/16, `metadata.google.internal`),
//! noms sans point (intranet), `*.local` / `*.internal`, adresses IPv6 qui embarquent une IPv4 interne
//! (::ffff:a.b.c.d, 64:ff9b::/96, 6to4), et tout nom de domaine dont la résolution DNS donne une adresse interne.
//!
//! Dérogation : UNIQUEMENT par configuration posée par le propriétaire, jamais par un paramètre d'outil
//! (un agent manipulé par une page ne peut donc pas s'ouvrir lui-même l'accès) :
//!  - variable `SPECTRA_ALLOW_HOSTS` : liste séparée par virgule, point-virgule ou espace de `hôte`,
//!    `hôte:port`, `hôte:*`, `*.domaine`, `http://hôte:port` ; sans port = ports 80 et 443 seulement ;
//!  - `SPECTRA_BASE_URL` (déjà posée pour les recettes) est autorisée d'office ;
//!  - fichier `%LOCALAPPDATA%/Spectra/net-policy.json` : `{"allow": ["localhost:8080"]}`.
//!    `localhost:P` couvre aussi `127.0.0.1:P` et `[::1]:P`.
//!  - `SPECTRA_NET_POLICY=off` coupe tout contrôle (déconseillé).
//! Mode du garde côté Chrome (`SPECTRA_NET_GUARD`) : `documents` (défaut : toutes les navigations, redirections
//! et iframes), `all` (aussi les sous-ressources : rendu de contenu non fiable), `off`.
//!
//! Limite connue : la résolution DNS de Chrome est indépendante de la nôtre (réattribution DNS entre deux
//! résolutions) ; le garde côté Chrome revérifie chaque saut de redirection, pas chaque connexion TCP.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
struct AllowEntry {
    /// minuscules, sans point final ; peut commencer par `*.`
    host: String,
    port: Port,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Port {
    /// 80 et 443
    Default,
    Any,
    One(u16),
}

#[derive(Debug, Clone, Default)]
pub struct NetPolicy {
    off: bool,
    allow: Vec<AllowEntry>,
}

/// Mode du garde côté Chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardMode {
    Off,
    Documents,
    All,
}

pub fn guard_mode() -> GuardMode {
    match std::env::var("SPECTRA_NET_GUARD").ok().as_deref().map(str::trim) {
        Some("off") | Some("0") => GuardMode::Off,
        Some("all") => GuardMode::All,
        _ => GuardMode::Documents,
    }
}

impl NetPolicy {
    /// Politique stricte, sans aucune dérogation.
    pub fn strict() -> Self {
        Self::default()
    }

    pub fn with_allow<I: IntoIterator<Item = S>, S: AsRef<str>>(list: I) -> Self {
        let mut p = Self::default();
        for s in list {
            p.add_allow(s.as_ref());
        }
        p
    }

    /// Désactivée (tout passe) : à ne jamais utiliser hors tests.
    pub fn disabled() -> Self {
        Self { off: true, allow: Vec::new() }
    }

    /// Politique du process : variables d'environnement + fichier utilisateur (voir l'en-tête du module).
    pub fn from_env() -> Self {
        let mut p = Self::default();
        if matches!(std::env::var("SPECTRA_NET_POLICY").ok().as_deref().map(str::trim), Some("off") | Some("0")) {
            p.off = true;
        }
        if let Ok(v) = std::env::var("SPECTRA_ALLOW_HOSTS") {
            for s in v.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|s| !s.is_empty()) {
                p.add_allow(s);
            }
        }
        if let Ok(v) = std::env::var("SPECTRA_BASE_URL") {
            p.add_allow(&v);
        }
        if let Some(path) = crate::launcher::spectra_home().join("net-policy.json").to_str().map(str::to_string) {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                    if let Some(arr) = v.get("allow").and_then(|a| a.as_array()) {
                        for s in arr.iter().filter_map(|s| s.as_str()) {
                            p.add_allow(s);
                        }
                    }
                }
            }
        }
        p
    }

    fn add_allow(&mut self, raw: &str) {
        let raw = raw.trim();
        if raw.is_empty() {
            return;
        }
        // accepte une URL complète
        let (scheme_port, rest) = match raw.split_once("://") {
            Some((scheme, rest)) => (if scheme.eq_ignore_ascii_case("https") { Some(443u16) } else { Some(80u16) }, rest),
            None => (None, raw),
        };
        let rest = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let rest = rest.rsplit('@').next().unwrap_or(rest);
        let (host, port) = if let Some(stripped) = rest.strip_prefix('[') {
            // [::1]:8080
            match stripped.split_once(']') {
                Some((h, tail)) => (h.to_string(), tail.strip_prefix(':').map(str::to_string)),
                None => return,
            }
        } else {
            match rest.rsplit_once(':') {
                Some((h, p)) if !h.contains(':') => (h.to_string(), Some(p.to_string())),
                _ => (rest.to_string(), None),
            }
        };
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return;
        }
        let port = match port.as_deref() {
            Some("*") => Port::Any,
            Some(p) => match p.parse::<u16>() {
                Ok(n) => Port::One(n),
                Err(_) => return,
            },
            None => match scheme_port {
                // une URL `http://hôte:port` sans port explicite = port par défaut du schéma
                Some(_) => Port::Default,
                None => Port::Default,
            },
        };
        let e = AllowEntry { host, port };
        if !self.allow.contains(&e) {
            self.allow.push(e);
        }
    }

    fn allowed_by_config(&self, host: &str, port: u16) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let loopback_literal = host == "127.0.0.1" || host == "::1";
        self.allow.iter().any(|e| {
            let port_ok = match e.port {
                Port::Any => true,
                Port::Default => port == 80 || port == 443,
                Port::One(p) => p == port,
            };
            if !port_ok {
                return false;
            }
            if let Some(suffix) = e.host.strip_prefix("*.") {
                return host.ends_with(&format!(".{suffix}"));
            }
            e.host == host || (e.host == "localhost" && loopback_literal)
        })
    }

    /// Contrôle sans réseau : schéma, nom, adresse littérale. `Ok(Some(host, port))` = encore à résoudre en DNS.
    pub fn check_static(&self, url: &str) -> Result<Option<(String, u16)>, String> {
        if self.off {
            return Ok(None);
        }
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err("URL vide".into());
        }
        if trimmed == "about:blank" || trimmed.starts_with("about:blank#") {
            return Ok(None);
        }
        let parsed = url::Url::parse(trimmed).map_err(|e| format!("URL illisible ({e})"))?;
        match parsed.scheme() {
            "http" | "https" => {}
            other => return Err(format!("schéma « {other}: » refusé (seuls http et https sont permis)")),
        }
        let port = parsed.port_or_known_default().unwrap_or(80);
        let Some(host) = parsed.host() else { return Err("URL sans hôte".into()) };
        match host {
            url::Host::Ipv4(ip) => {
                let h = ip.to_string();
                if self.allowed_by_config(&h, port) {
                    return Ok(None);
                }
                match classify_ip(IpAddr::V4(ip)) {
                    Some(why) => Err(deny_msg(&h, why)),
                    None => Ok(None),
                }
            }
            url::Host::Ipv6(ip) => {
                let h = ip.to_string();
                if self.allowed_by_config(&h, port) {
                    return Ok(None);
                }
                match classify_ip(IpAddr::V6(ip)) {
                    Some(why) => Err(deny_msg(&h, why)),
                    None => Ok(None),
                }
            }
            url::Host::Domain(d) => {
                let d = d.trim_end_matches('.').to_ascii_lowercase();
                if self.allowed_by_config(&d, port) {
                    return Ok(None);
                }
                if let Some(why) = classify_name(&d) {
                    return Err(deny_msg(&d, why));
                }
                Ok(Some((d, port)))
            }
        }
    }

    /// Contrôle complet : statique, puis résolution DNS du nom (toute adresse interne = refus).
    pub async fn check(&self, url: &str) -> Result<(), String> {
        let Some((host, port)) = self.check_static(url)? else { return Ok(()) };
        for ip in resolve_cached(&host, port).await {
            if let Some(why) = classify_ip(ip) {
                return Err(format!(
                    "« {host} » se résout vers {ip} ({why}) : refusé. {}",
                    HINT
                ));
            }
        }
        Ok(())
    }

    /// Nombre d'entrées autorisées par configuration (diagnostic).
    pub fn allow_count(&self) -> usize {
        self.allow.len()
    }

    pub fn is_off(&self) -> bool {
        self.off
    }
}

const HINT: &str = "Pour un serveur de développement local, le propriétaire le déclare dans SPECTRA_ALLOW_HOSTS (ex. localhost:8080) ; aucun paramètre d'outil ne peut l'autoriser.";

fn deny_msg(host: &str, why: &str) -> String {
    format!("« {host} » refusé ({why}). {HINT}")
}

/// Politique globale du process (lue une fois).
pub fn global() -> &'static NetPolicy {
    static P: OnceLock<NetPolicy> = OnceLock::new();
    P.get_or_init(NetPolicy::from_env)
}

/// Raison de refus d'un nom d'hôte (sans point, interne, métadonnées), ou `None`.
pub fn classify_name(host: &str) -> Option<&'static str> {
    let h = host.trim_end_matches('.');
    if h == "localhost" || h.ends_with(".localhost") || h == "localhost.localdomain" {
        return Some("boucle locale");
    }
    if h.ends_with(".local") || h.ends_with(".internal") || h.ends_with(".localdomain") || h.ends_with(".home.arpa") || h.ends_with(".lan") || h.ends_with(".intranet") || h.ends_with(".corp") {
        return Some("nom de réseau interne");
    }
    if h == "metadata" || h == "instance-data" {
        return Some("métadonnées cloud");
    }
    if !h.contains('.') {
        return Some("nom sans point (réseau interne)");
    }
    None
}

/// Raison de refus d'une adresse IP, ou `None` si elle est publique.
pub fn classify_ip(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(ip: Ipv4Addr) -> Option<&'static str> {
    let o = ip.octets();
    if o[0] == 0 {
        return Some("0.0.0.0/8");
    }
    if o[0] == 10 {
        return Some("réseau privé 10/8");
    }
    if o[0] == 100 && (64..128).contains(&o[1]) {
        return Some("partage d'adresses opérateur 100.64/10");
    }
    if o[0] == 127 {
        return Some("boucle locale 127/8");
    }
    if o[0] == 169 && o[1] == 254 {
        return Some("lien local / métadonnées cloud 169.254/16");
    }
    if o[0] == 172 && (16..32).contains(&o[1]) {
        return Some("réseau privé 172.16/12");
    }
    if o[0] == 192 && o[1] == 0 && o[2] == 0 {
        return Some("192.0.0.0/24");
    }
    if o[0] == 192 && o[1] == 168 {
        return Some("réseau privé 192.168/16");
    }
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return Some("banc d'essai réseau 198.18/15");
    }
    if o[0] >= 224 {
        return Some("multidiffusion / réservé");
    }
    None
}

fn classify_v6(ip: Ipv6Addr) -> Option<&'static str> {
    if ip.is_unspecified() {
        return Some("adresse non spécifiée ::");
    }
    if ip.is_loopback() {
        return Some("boucle locale ::1");
    }
    let s = ip.segments();
    // ::ffff:a.b.c.d (IPv4 mappée) et ::a.b.c.d (compatible, obsolète)
    if s[0..5] == [0, 0, 0, 0, 0] && (s[5] == 0xffff || s[5] == 0) {
        let v4 = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
        return classify_v4(v4).map(|_| "IPv4 interne encapsulée en IPv6");
    }
    // NAT64 64:ff9b::/96
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        let v4 = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
        return classify_v4(v4).map(|_| "IPv4 interne via NAT64");
    }
    // 6to4 2002::/16 : l'IPv4 est dans les segments 1 et 2
    if s[0] == 0x2002 {
        let v4 = Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8);
        return classify_v4(v4).map(|_| "IPv4 interne via 6to4");
    }
    if s[0] == 0x2001 && s[1] == 0 {
        return Some("Teredo");
    }
    if (s[0] & 0xfe00) == 0xfc00 {
        return Some("réseau privé fc00::/7");
    }
    if (s[0] & 0xffc0) == 0xfe80 {
        return Some("lien local fe80::/10");
    }
    if (s[0] & 0xffc0) == 0xfec0 {
        return Some("site-local fec0::/10");
    }
    if (s[0] & 0xff00) == 0xff00 {
        return Some("multidiffusion ff00::/8");
    }
    None
}

type DnsCache = Mutex<HashMap<(String, u16), (Instant, Vec<IpAddr>)>>;

fn dns_cache() -> &'static DnsCache {
    static C: OnceLock<DnsCache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Résolution DNS bornée (3 s) et mémorisée 30 s. Échec = liste vide (Chrome échouera de lui-même).
async fn resolve_cached(host: &str, port: u16) -> Vec<IpAddr> {
    let key = (host.to_string(), port);
    if let Ok(c) = dns_cache().lock() {
        if let Some((t, v)) = c.get(&key) {
            if t.elapsed() < Duration::from_secs(30) {
                return v.clone();
            }
        }
    }
    let res = tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host((host, port))).await;
    let ips: Vec<IpAddr> = match res {
        Ok(Ok(it)) => it.map(|sa| sa.ip()).collect(),
        _ => Vec::new(),
    };
    if let Ok(mut c) = dns_cache().lock() {
        if c.len() > 512 {
            c.clear();
        }
        c.insert(key, (Instant::now(), ips.clone()));
    }
    ips
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied(p: &NetPolicy, u: &str) -> bool {
        p.check_static(u).is_err()
    }

    #[test]
    fn refuse_boucle_locale_et_prives() {
        let p = NetPolicy::strict();
        for u in [
            "http://127.0.0.1/",
            "http://127.1.2.3:8080/x",
            "http://localhost:8080/",
            "http://LOCALHOST./",
            "http://foo.localhost/",
            "http://[::1]/",
            "http://10.0.0.5/",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://0.0.0.0:80/",
            "http://100.64.0.1/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://intranet/",
            "http://imprimante.local/",
        ] {
            assert!(denied(&p, u), "devrait être refusé : {u}");
        }
    }

    #[test]
    fn refuse_formes_deguisees() {
        let p = NetPolicy::strict();
        for u in [
            "http://2130706433/",               // décimal = 127.0.0.1
            "http://0x7f.0.0.1/",               // hexa
            "http://0177.0.0.1/",               // octal
            "http://127.1/",                    // abrégé
            "http://[::ffff:127.0.0.1]/",       // IPv4 mappée
            "http://[::ffff:7f00:1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[64:ff9b::a00:1]/",         // NAT64 vers 10.0.0.1
            "http://[2002:a00:1::]/",           // 6to4 vers 10.0.0.1
            "http://user:pw@127.0.0.1/",
            "http://evil.com@127.0.0.1/",
        ] {
            assert!(denied(&p, u), "devrait être refusé : {u}");
        }
    }

    #[test]
    fn refuse_schemas_exotiques() {
        let p = NetPolicy::strict();
        for u in [
            "file:///C:/Windows/win.ini",
            "file://localhost/etc/passwd",
            "data:text/html,<script>1</script>",
            "javascript:alert(1)",
            "chrome://settings",
            "chrome-extension://abc/x.html",
            "ftp://example.com/",
            "view-source:https://example.com",
            "blob:https://example.com/uuid",
            "devtools://devtools/bundled/inspector.html",
            "ws://example.com/",
            "",
        ] {
            assert!(denied(&p, u), "devrait être refusé : {u}");
        }
    }

    #[test]
    fn accepte_le_public_et_about_blank() {
        let p = NetPolicy::strict();
        for u in [
            "https://example.com/",
            "http://example.com:8080/x?y=1#z",
            "https://docs.rs/tokio",
            "http://93.184.216.34/",
            "http://[2606:4700:4700::1111]/",
            "about:blank",
        ] {
            assert!(p.check_static(u).is_ok(), "devrait passer : {u}");
        }
        // un nom public reste à résoudre
        assert_eq!(p.check_static("https://example.com/").unwrap(), Some(("example.com".to_string(), 443)));
        assert_eq!(p.check_static("http://93.184.216.34/").unwrap(), None);
    }

    #[test]
    fn derogation_localhost_8080_par_configuration() {
        let p = NetPolicy::with_allow(["localhost:8080"]);
        assert!(p.check_static("http://localhost:8080/").is_ok());
        assert!(p.check_static("http://localhost:8080/a/b?c=d").is_ok());
        assert!(p.check_static("http://127.0.0.1:8080/").is_ok(), "localhost:P couvre 127.0.0.1:P");
        assert!(p.check_static("http://[::1]:8080/").is_ok());
        // les autres ports et les autres hôtes internes restent refusés
        assert!(denied(&p, "http://localhost:9000/"));
        assert!(denied(&p, "http://localhost/"));
        assert!(denied(&p, "http://127.0.0.1:8081/"));
        assert!(denied(&p, "http://169.254.169.254/"));
        assert!(denied(&p, "http://10.0.0.1:8080/"));
        assert!(denied(&p, "file:///etc/passwd"));
    }

    #[test]
    fn formes_de_configuration() {
        let p = NetPolicy::with_allow(["http://localhost:5173/", "192.168.1.20:*", "*.dev.test", "intranet.exemple.fr", "[::1]:3000"]);
        assert!(p.check_static("http://localhost:5173/x").is_ok());
        assert!(p.check_static("http://192.168.1.20:9999/").is_ok());
        assert!(p.check_static("http://192.168.1.21:9999/").is_err());
        assert!(p.check_static("http://app.dev.test/").is_ok());
        assert!(p.check_static("http://[::1]:3000/").is_ok());
        assert!(p.check_static("http://[::1]:3001/").is_err());
        // sans port = 80/443 seulement
        assert!(p.check_static("https://intranet.exemple.fr/").is_ok());
        assert_eq!(p.allow_count(), 5);
    }

    #[test]
    fn politique_desactivee_laisse_tout_passer() {
        let p = NetPolicy::disabled();
        assert!(p.check_static("file:///etc/passwd").is_ok());
        assert!(p.check_static("http://127.0.0.1/").is_ok());
    }

    #[test]
    fn classification_adresses() {
        assert!(classify_ip("8.8.8.8".parse().unwrap()).is_none());
        assert!(classify_ip("172.15.0.1".parse().unwrap()).is_none());
        assert!(classify_ip("172.32.0.1".parse().unwrap()).is_none());
        assert!(classify_ip("100.63.0.1".parse().unwrap()).is_none());
        assert!(classify_ip("100.128.0.1".parse().unwrap()).is_none());
        assert!(classify_ip("2606:4700::1".parse().unwrap()).is_none());
        assert!(classify_ip("::ffff:8.8.8.8".parse().unwrap()).is_none());
        assert!(classify_ip("fc00::1".parse().unwrap()).is_some());
        assert!(classify_ip("fdff::1".parse().unwrap()).is_some());
        assert!(classify_ip("ff02::1".parse().unwrap()).is_some());
        assert!(classify_ip("224.0.0.1".parse().unwrap()).is_some());
    }

    #[tokio::test]
    async fn check_async_refuse_sans_dns_pour_les_litteraux() {
        let p = NetPolicy::strict();
        assert!(p.check("http://127.0.0.1:1/").await.is_err());
        assert!(p.check("about:blank").await.is_ok());
        let e = p.check("http://localhost:8080/").await.unwrap_err();
        assert!(e.contains("SPECTRA_ALLOW_HOSTS"), "le message dit comment déroger : {e}");
    }
}
