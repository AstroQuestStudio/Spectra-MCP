//! Identité d'agent vérifiable (Web Bot Auth) : au lieu de se déguiser en humain, Spectra peut SIGNER ses
//! navigations (HTTP Message Signatures, RFC 9421, Ed25519). Le site vérifie la signature avec la clé
//! publique publiée par le propriétaire et décide en connaissance de cause.
//!
//! Désactivé par défaut. Activé UNIQUEMENT par la configuration du propriétaire, jamais par un paramètre
//! d'outil : signer, c'est s'identifier. La clé privée ne sort jamais du disque local.
//!  - `SPECTRA_BOT_AUTH_AGENT` : URL https qui publie la clé (active la signature) ;
//!  - `SPECTRA_BOT_AUTH_KEY` : clé privée PEM (défaut `<données>/Spectra/identity/ed25519.pem`) ;
//!  - `SPECTRA_BOT_AUTH_HOSTS` : ne signer que pour ces hôtes (`exemple.fr,*.exemple.fr`) ; vide = tous ;
//!  - `SPECTRA_BOT_AUTH_FORMAT` : `cloudflare` (défaut) ou `ietf`.
//!
//! Deux formats parce que les sources se contredisent (vérifié le 2026-12-30) : la documentation de Cloudflare
//! ne veut `Signature-Agent` qu'en chaîne, draft-ietf-webbotauth-httpsig-protocol-01 impose un dictionnaire.

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Durée de validité d'une signature de requête (s). Courte : une signature captée ne se rejoue pas.
const REQUEST_TTL_S: u64 = 60;
const LABEL: &str = "sig1";
pub const DIRECTORY_PATH: &str = "/.well-known/http-message-signatures-directory";
pub const DIRECTORY_TYPE: &str = "application/http-message-signatures-directory+json";
/// En-tête DER d'une clé privée Ed25519 PKCS#8 v1 : suivi des 32 octets de la graine (lisible par OpenSSL).
const PKCS8_PREFIX: [u8; 16] = [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Cloudflare,
    Ietf,
}

pub struct Identity {
    key: Ed25519KeyPair,
    keyid: String,
    /// Origine https qui publie la clé, sans `/` final.
    agent: String,
    format: Format,
    hosts: Vec<String>,
}

pub fn default_key_path() -> PathBuf {
    std::env::var_os("SPECTRA_BOT_AUTH_KEY")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::launcher::spectra_home().join("identity").join("ed25519.pem"))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    SystemRandom::new().fill(&mut b).map_err(|_| anyhow::anyhow!("générateur aléatoire du système indisponible"))?;
    Ok(b)
}

/// Crée une clé. Refuse d'écraser un fichier existant : une clé perdue, c'est une identité à réenregistrer.
pub fn create_key(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
    }
    let der = [&PKCS8_PREFIX[..], &random::<32>()?[..]].concat();
    let pem = format!("-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", STANDARD.encode(der));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(path).with_context(|| format!("{} existe déjà ou n'est pas accessible : clé non remplacée", path.display()))?;
    std::io::Write::write_all(&mut f, pem.as_bytes())?;
    Ok(())
}

fn parse_key(pem: &str) -> Result<Ed25519KeyPair> {
    let b64: String = pem.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("-----")).collect();
    let der = STANDARD.decode(b64).context("clé PEM illisible")?;
    Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der).map_err(|e| anyhow::anyhow!("clé Ed25519 PKCS#8 invalide : {e}"))
}

/// Valide l'URL de l'agent et la réduit à son origine.
fn agent_origin(raw: &str) -> Result<String> {
    let u = url::Url::parse(raw.trim()).with_context(|| format!("SPECTRA_BOT_AUTH_AGENT invalide : {raw}"))?;
    if u.scheme() != "https" {
        bail!("SPECTRA_BOT_AUTH_AGENT doit être en https : {raw}");
    }
    if u.path() != "/" || u.query().is_some() || u.fragment().is_some() || !u.username().is_empty() {
        bail!("SPECTRA_BOT_AUTH_AGENT doit être une origine seule (https://bot.exemple.fr) : {raw}");
    }
    let origin = u.origin().ascii_serialization();
    // va entre guillemets dans un en-tête : l'analyseur d'URL laisse passer `"` dans un nom d'hôte
    if !origin.chars().all(|c| c.is_ascii_alphanumeric() || ".-:/[]".contains(c)) {
        bail!("SPECTRA_BOT_AUTH_AGENT contient un caractère interdit : {raw}");
    }
    Ok(origin)
}

/// Composant `@authority` : hôte en minuscules, port seulement s'il n'est pas celui du schéma.
fn authority(u: &url::Url) -> Option<String> {
    let host = u.host_str()?.to_ascii_lowercase();
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

fn is_loopback(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost",
        None => false,
    }
}

impl Identity {
    pub fn new(pem: &str, agent: &str, format: Format, hosts: Vec<String>) -> Result<Self> {
        let key = parse_key(pem)?;
        let keyid = thumbprint(key.public_key().as_ref());
        Ok(Self { key, keyid, agent: agent_origin(agent)?, format, hosts })
    }

    /// `Ok(None)` : identité non configurée. `Err` : configurée mais inutilisable (à dire, pas à taire).
    pub fn from_env() -> Result<Option<Self>> {
        let Some(agent) = std::env::var("SPECTRA_BOT_AUTH_AGENT").ok().filter(|v| !v.trim().is_empty()) else { return Ok(None) };
        let format = match std::env::var("SPECTRA_BOT_AUTH_FORMAT").ok().as_deref().map(str::trim) {
            None | Some("") | Some("cloudflare") => Format::Cloudflare,
            Some("ietf") => Format::Ietf,
            Some(x) => bail!("SPECTRA_BOT_AUTH_FORMAT inconnu : {x} (cloudflare | ietf)"),
        };
        let hosts = std::env::var("SPECTRA_BOT_AUTH_HOSTS")
            .unwrap_or_default()
            .split([',', ';', ' '])
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        let path = default_key_path();
        let pem = std::fs::read_to_string(&path)
            .with_context(|| format!("clé d'identité absente ou illisible : {} (spectra-server identity init)", path.display()))?;
        Self::new(&pem, &agent, format, hosts).map(Some)
    }

    pub fn keyid(&self) -> &str {
        &self.keyid
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// Faut-il s'identifier auprès de cette URL ? https seulement (en clair, n'importe qui lirait la
    /// signature), sauf la boucle locale pour les essais.
    pub fn applies_to(&self, u: &url::Url) -> bool {
        if u.scheme() != "https" && !(u.scheme() == "http" && is_loopback(u)) {
            return false;
        }
        let Some(host) = u.host_str().map(str::to_ascii_lowercase) else { return false };
        self.hosts.is_empty()
            || self.hosts.iter().any(|h| match h.strip_prefix("*.") {
                Some(d) => host.strip_suffix(d).is_some_and(|p| p.ends_with('.')),
                None => *h == host,
            })
    }

    fn sign(&self, base: &str) -> String {
        STANDARD.encode(self.key.sign(base.as_bytes()).as_ref())
    }

    /// En-têtes à ajouter à une requête vers `url` ; `None` si cette URL n'est pas à signer.
    pub fn request_headers(&self, url: &str) -> Option<Vec<(&'static str, String)>> {
        let u = url::Url::parse(url).ok()?;
        if !self.applies_to(&u) {
            return None;
        }
        let nonce = STANDARD.encode(random::<64>().ok()?);
        let now = crate::console::now_ms() / 1000;
        Some(self.request_headers_at(&authority(&u)?, now, now + REQUEST_TTL_S, &nonce, LABEL))
    }

    fn request_headers_at(&self, authority: &str, created: u64, expires: u64, nonce: &str, label: &str) -> Vec<(&'static str, String)> {
        let agent = format!("\"{}\"", self.agent);
        let (component, header) = match self.format {
            Format::Cloudflare => ("\"signature-agent\"".to_string(), agent.clone()),
            Format::Ietf => (format!("\"signature-agent\";key=\"{label}\""), format!("{label}={agent}")),
        };
        let params = format!(
            "(\"@authority\" {component});created={created};keyid=\"{}\";alg=\"ed25519\";expires={expires};nonce=\"{nonce}\";tag=\"web-bot-auth\"",
            self.keyid
        );
        let base = format!("\"@authority\": {authority}\n{component}: {agent}\n\"@signature-params\": {params}");
        vec![
            ("Signature-Agent", header),
            ("Signature-Input", format!("{label}={params}")),
            ("Signature", format!("{label}=:{}:", self.sign(&base))),
        ]
    }

    /// Annuaire public (JWKS) à publier sous `DIRECTORY_PATH` : ne contient que la clé PUBLIQUE.
    pub fn directory_body(&self) -> String {
        let x = URL_SAFE_NO_PAD.encode(self.key.public_key().as_ref());
        format!(r#"{{"keys":[{{"kty":"OKP","crv":"Ed25519","kid":"{}","x":"{x}","use":"sig"}}]}}"#, self.keyid)
    }

    /// En-têtes de la réponse de l'annuaire, signés : preuve que son hôte détient la clé privée.
    pub fn directory_headers(&self, ttl_s: u64) -> Result<Vec<(&'static str, String)>> {
        let now = crate::console::now_ms() / 1000;
        let nonce = STANDARD.encode(random::<64>()?);
        self.directory_headers_at(now, now + ttl_s, Some(&nonce), LABEL)
    }

    fn directory_headers_at(&self, created: u64, expires: u64, nonce: Option<&str>, label: &str) -> Result<Vec<(&'static str, String)>> {
        let auth = authority(&url::Url::parse(&self.agent)?).context("agent sans hôte")?;
        let keyid = &self.keyid;
        let mut out = vec![("Content-Type", DIRECTORY_TYPE.to_string())];
        let (params, base) = match self.format {
            Format::Cloudflare => {
                let nonce = nonce.unwrap_or_default();
                let p = format!("(\"@authority\";req);alg=\"ed25519\";keyid=\"{keyid}\";nonce=\"{nonce}\";tag=\"http-message-signatures-directory\";created={created};expires={expires}");
                let b = format!("\"@authority\";req: {auth}\n\"@signature-params\": {p}");
                (p, b)
            }
            Format::Ietf => {
                let digest = format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(self.directory_body())));
                let p = format!("(\"@authority\";req \"content-digest\");created={created};expires={expires};keyid=\"{keyid}\";tag=\"http-message-signatures-directory\"");
                let b = format!("\"@authority\";req: {auth}\n\"content-digest\": {digest}\n\"@signature-params\": {p}");
                out.push(("Content-Digest", digest));
                (p, b)
            }
        };
        out.push(("Signature-Input", format!("{label}={params}")));
        out.push(("Signature", format!("{label}=:{}:", self.sign(&base))));
        Ok(out)
    }
}

/// Empreinte JWK (RFC 7638, membres d'une clé OKP dans l'ordre de RFC 8037 A.3).
fn thumbprint(public: &[u8]) -> String {
    let x = URL_SAFE_NO_PAD.encode(public);
    URL_SAFE_NO_PAD.encode(Sha256::digest(format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#)))
}

/// Identité de ce serveur, lue une seule fois. Mal configurée : signalée dans les journaux, rien n'est signé.
pub fn global() -> Option<&'static Identity> {
    static I: OnceLock<Option<Identity>> = OnceLock::new();
    I.get_or_init(|| {
        Identity::from_env().unwrap_or_else(|e| {
            tracing::error!("identité Web Bot Auth configurée mais inutilisable, les requêtes ne sont PAS signées : {e:#}");
            None
        })
    })
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clé d'ESSAI publique de la RFC 9421 (annexe B.1.4) : jamais une vraie identité.
    const RFC_KEY: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIJ+DYvh6SEqVTm50DFtMDoQikTmiCqirVv9mWG9qfSnF\n-----END PRIVATE KEY-----";
    const AGENT: &str = "https://signature-agent.test";

    fn id(format: Format, hosts: &[&str]) -> Identity {
        Identity::new(RFC_KEY, AGENT, format, hosts.iter().map(|s| s.to_string()).collect()).unwrap()
    }

    #[test]
    fn official_vector_e21_dictionary() {
        let nonce = "n9p433xm+NJ3ph3upfBIGmsuwHw387YV7Q/F+6BSpGCVjYCqQw6rznNA8PVVLySrAWsv0hQtFioQb6E1YsauiA==";
        let h = id(Format::Ietf, &[]).request_headers_at("example.com", 1735689600, 4889289600, nonce, "sig2");
        assert_eq!(h[0].1, "sig2=\"https://signature-agent.test\"");
        assert_eq!(h[2].1, "sig2=:CGokAoY/FrPpyuzTe1Fb2kLTAH9Idw6qSFd1+D77r1firsMRCxeuLu5e6O+ek3zQgDMAzjiXtLVfqE00xnABCQ==:");
    }

    #[test]
    fn official_vector_e22_string() {
        let nonce = "e8N7S2MFd/qrd6T2R3tdfAuuANngKI7LFtKYI/vowzk4lAZYadIX6wW25MwG7DCT9RUKAJ0qVkU0mEeLElW1qg==";
        let h = id(Format::Cloudflare, &[]).request_headers_at("example.com", 1735689600, 1735693200, nonce, "sig2");
        assert_eq!(h[0].1, "\"https://signature-agent.test\"");
        assert_eq!(h[2].1, "sig2=:jdq0SqOwHdyHr9+r5jw3iYZH6aNGKijYp/EstF4RQTQdi5N5YYKrD+mCT1HA1nZDsi6nJKuHxUi/5Syp3rLWBA==:");
    }

    #[test]
    fn official_vector_e23_directory() {
        let i = id(Format::Ietf, &[]);
        assert_eq!(
            i.directory_body(),
            r#"{"keys":[{"kty":"OKP","crv":"Ed25519","kid":"poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U","x":"JrQLj5P_89iXES9-vFgrIy29clF9CC_oPPsw3c5D0bs","use":"sig"}]}"#
        );
        let h = i.directory_headers_at(1735689600, 4889289600, None, "binding").unwrap();
        assert_eq!(h[1].1, "sha-256=:CADMT2aBdV/rqQr/NIru64ERQkCobVvllA4V0fLFDu0=:");
        assert_eq!(h[3].1, "binding=:l6P8R67tm3kujAxbHWio7ll01qrEZ0dKD/WWlGhNYEmTnFZM8Wt0VQ9zqGfvo7T/UMkBxsigzChM1Gpz7gOVBg==:");
    }

    #[test]
    fn signs_only_where_the_owner_said_so() {
        let u = |s: &str| url::Url::parse(s).unwrap();
        let all = id(Format::Cloudflare, &[]);
        assert!(all.applies_to(&u("https://example.com/a")));
        assert!(!all.applies_to(&u("http://example.com/a")), "jamais en clair");
        assert!(all.applies_to(&u("http://127.0.0.1:8080/")));
        assert!(!all.applies_to(&u("data:text/html,x")));
        let some = id(Format::Cloudflare, &["exemple.fr", "*.shop.test"]);
        assert!(some.applies_to(&u("https://exemple.fr/")));
        assert!(!some.applies_to(&u("https://www.exemple.fr/")));
        assert!(some.applies_to(&u("https://a.shop.test/")));
        assert!(!some.applies_to(&u("https://shop.test/")));
        assert!(!some.applies_to(&u("https://evilshop.test/")));
    }

    #[test]
    fn authority_drops_default_ports_only() {
        let a = |s: &str| authority(&url::Url::parse(s).unwrap()).unwrap();
        assert_eq!(a("https://EXAMPLE.com:443/x"), "example.com");
        assert_eq!(a("https://example.com:8443/x"), "example.com:8443");
        assert_eq!(a("http://[::1]:80/"), "[::1]");
    }

    #[test]
    fn agent_must_be_an_https_origin() {
        for bad in ["http://a.fr", "https://a.fr/x", "https://a.fr/?q", "https://u@a.fr", "a.fr", "https://a.fr\"x"] {
            assert!(agent_origin(bad).is_err(), "{bad}");
        }
        assert_eq!(agent_origin("https://Bot.Exemple.fr/").unwrap(), "https://bot.exemple.fr");
    }

    #[test]
    fn a_key_is_never_overwritten_nor_readable_by_others() {
        let dir = std::env::temp_dir().join(format!("spectra-id-{}", std::process::id()));
        let p = dir.join("k.pem");
        create_key(&p).unwrap();
        let first = std::fs::read_to_string(&p).unwrap();
        assert!(create_key(&p).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), first);
        Identity::new(&first, AGENT, Format::Cloudflare, vec![]).unwrap();
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&p).unwrap().permissions()) & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
