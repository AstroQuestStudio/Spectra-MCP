//! Sous-commandes pour le propriétaire (jamais exposées à l'agent) : `identity` et `doctor`.

use serde_json::json;
use spectra_cdp::identity::{create_key, default_key_path, Identity, DIRECTORY_PATH};
use spectra_cdp::launcher::{self, LaunchMode};

const IDENTITY_USAGE: &str = "usage : spectra-server identity <init | show | directory [--ttl S] | sign URL>\n\
  init       crée la clé privée (n'écrase jamais une clé existante)\n\
  show       identité active, d'après SPECTRA_BOT_AUTH_AGENT\n\
  directory  annuaire public à publier : URL, en-têtes signés (valables S secondes, défaut 86400), corps\n\
  sign       en-têtes signés pour une URL (pour vérifier avec curl)";

/// Rend le code de sortie : 0 fait, 1 erreur, 2 usage.
pub fn identity(args: &[String]) -> i32 {
    let res = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["init"] => {
            let path = default_key_path();
            create_key(&path).map(|()| json!({ "created": path, "next": "définis SPECTRA_BOT_AUTH_AGENT=https://ton-domaine puis : spectra-server identity directory" }))
        }
        ["show"] => configured().map(|i| json!({ "agent": i.agent(), "keyid": i.keyid(), "key_path": default_key_path() })),
        ["directory"] => directory(86_400),
        ["directory", "--ttl", s] => match s.parse() {
            Ok(ttl) if (10..=604_800).contains(&ttl) => directory(ttl),
            _ => Err(anyhow::anyhow!("--ttl attend un nombre de secondes entre 10 et 604800")),
        },
        ["sign", url] => configured().and_then(|i| {
            let h = i.request_headers(url).ok_or_else(|| anyhow::anyhow!("cette URL n'est pas à signer (https seulement, hôtes de SPECTRA_BOT_AUTH_HOSTS)"))?;
            Ok(json!({ "url": url, "headers": to_map(h) }))
        }),
        _ => {
            eprintln!("{IDENTITY_USAGE}");
            return 2;
        }
    };
    match res {
        Ok(v) => {
            println!("{v:#}");
            0
        }
        Err(e) => {
            eprintln!("ERR {e:#}");
            1
        }
    }
}

fn configured() -> anyhow::Result<Identity> {
    Identity::from_env()?.ok_or_else(|| anyhow::anyhow!("aucune identité : définis SPECTRA_BOT_AUTH_AGENT=https://ton-domaine (docs/IDENTITY.md)"))
}

fn to_map(h: Vec<(&'static str, String)>) -> serde_json::Map<String, serde_json::Value> {
    h.into_iter().map(|(k, v)| (k.to_string(), v.into())).collect()
}

fn directory(ttl: u64) -> anyhow::Result<serde_json::Value> {
    let i = configured()?;
    Ok(json!({ "url": format!("{}{DIRECTORY_PATH}", i.agent()), "headers": to_map(i.directory_headers(ttl)?), "body": i.directory_body() }))
}

/// Vérifie que tout marche ICI, en lançant vraiment un Chrome jetable. Format `spectra.doctor/1`.
/// Code de sortie : 0 si Chrome démarre et répond, 1 sinon.
pub async fn doctor() -> i32 {
    let home = launcher::spectra_home();
    let probe = home.join(format!(".doctor-{}", std::process::id()));
    let writable = std::fs::create_dir_all(&home).and_then(|()| std::fs::write(&probe, b"")).is_ok();
    let _ = std::fs::remove_file(&probe);
    let node = tokio::process::Command::new("node").arg("--version").output().await.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let identity = match Identity::from_env() {
        Ok(None) => json!({ "configured": false }),
        Ok(Some(i)) => json!({ "configured": true, "agent": i.agent(), "keyid": i.keyid() }),
        Err(e) => json!({ "configured": true, "error": format!("{e:#}") }),
    };
    let key = format!("spectra-doctor-{}", std::process::id());
    let started = std::time::Instant::now();
    let chrome = browser_check(&key).await;
    let ms = started.elapsed().as_millis() as u64;
    let profile = launcher::profile_dir_for(&key);
    launcher::kill_shared_chrome(&profile);
    let _ = std::fs::remove_dir_all(&profile); // profil jetable, créé ci-dessus
    let ok = chrome.is_ok() && writable;
    let chrome = match chrome {
        Ok(mut v) => {
            v["ready_ms"] = ms.into();
            v
        }
        Err(e) => json!({ "error": format!("{e:#}") }),
    };
    let report = json!({
        "schema": "spectra.doctor/1",
        "ok": ok,
        "version": env!("CARGO_PKG_VERSION"),
        "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "data_dir": { "path": home, "writable": writable },
        "chrome": chrome,
        "sandbox": std::env::var("SPECTRA_NO_SANDBOX").as_deref() != Ok("1"),
        "node": node,
        "identity": identity,
    });
    println!("{report:#}");
    i32::from(!ok)
}

async fn browser_check(key: &str) -> anyhow::Result<serde_json::Value> {
    // fenêtre demandée : on mesure le mode réellement obtenu sur cette machine
    let out = launcher::launch_or_attach_ex(key, LaunchMode::Spawn, false, None, true).await?;
    let version = out.browser.version().await?;
    let page = out.browser.new_page("about:blank").await?;
    let webdriver: bool = page.evaluate("navigator.webdriver === true").await?.into_value()?;
    Ok(json!({ "product": version.product, "headless": out.headless, "seen_by_sites": { "user_agent": version.user_agent, "webdriver": webdriver } }))
}
