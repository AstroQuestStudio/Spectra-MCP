mod cli;

use rmcp::transport::stdio;
use rmcp::ServiceExt;
use spectra_tools::SpectraTools;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // stdout est réservé au protocole MCP (JSON-RPC) — tous les logs vont sur stderr.
    //
    // `chromiumoxide` loggue en ERROR chaque message CDP qu'il échoue à
    // désérialiser — en pratique, presque exclusivement
    // Network.requestWillBeSentExtraInfo/responseReceivedExtraInfo, dont un
    // champ (`resourceIPAddressSpace: "Loopback"`, une valeur d'enum ajoutée
    // par Chrome mais absente de la version d'enum couverte par
    // `chromiumoxide_cdp 0.7.0`) fait échouer toute la désérialisation du
    // message. Sur une session de navigation normale, ça représentait ~99.8%
    // du volume de logs (6929 lignes sur 6945 mesurées sur une seule
    // navigation). Ce n'est pas fatal : `Handler` avale l'erreur et continue
    // sa boucle d'événements normalement (vérifié en lisant son code), donc
    // aucune fonctionnalité n'est perdue — seul le bruit l'est, ici.
    let default_filter = "info,chromiumoxide::conn=off,chromiumoxide::handler=off";
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter)))
        .init();

    // Sous-commandes sans navigateur partagé : voir cli.rs.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.first().map(String::as_str) {
        Some("identity") => std::process::exit(cli::identity(&argv[1..])),
        Some("doctor") => std::process::exit(cli::doctor().await),
        _ => {}
    }

    tracing::info!("spectra-server démarrage (stdio)");

    // Auto-guérison des Chrome orphelins laissés par un hard-kill du dernier
    // serveur attaché à un profil (voir launcher::sweep_orphaned_chromes) —
    // avant toute autre chose, pour ne jamais laisser une session future
    // attacher par erreur un Chrome déjà orphelin plutôt que d'en spawn un propre.
    spectra_cdp::launcher::sweep_orphaned_chromes();

    // Sous-commande sans MCP : `spectra-server capture <url> [--timeout S] [--json-responses] [--project DIR] [--session ID] [--out FICHIER]`
    // (voir docs/RENDER.md). Écrit le JSON `spectra.render/1` sur stdout.
    if argv.first().map(String::as_str) == Some("capture") {
        return capture_cli(&argv[1..]).await;
    }

    let tools = SpectraTools::new();
    // Un signal pendant la poignée de main compte aussi : tout est dans la même course.
    let served = async {
        let service = tools.clone().serve(stdio()).await?;
        service.waiting().await?;
        anyhow::Ok(())
    };
    let res = tokio::select! {
        r = served => r,
        () = stop_signal() => Ok(()),
    };
    // Le client est parti ou nous demande d'arrêter (`docker stop`, SIGTERM) : fermer Chrome, sinon il reste
    // en mémoire jusqu'au prochain démarrage de Spectra. Borné : on sort de toute façon.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), tools.shutdown()).await;
    drop(tools);
    if let Err(e) = &res {
        tracing::error!("arrêt sur erreur : {e:#}");
    }
    // exit : la lecture de stdin par tokio est un thread bloquant qui retiendrait la fin du process
    std::process::exit(i32::from(res.is_err()))
}

/// Se termine à la première demande d'arrêt du système.
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let (Ok(mut term), Ok(mut int), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup())) else {
            return std::future::pending().await;
        };
        tokio::select! { _ = term.recv() => {} _ = int.recv() => {} _ = hup.recv() => {} }
    }
    #[cfg(not(unix))]
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn capture_cli(args: &[String]) -> anyhow::Result<()> {
    let mut url: Option<String> = None;
    let (mut timeout, mut json_responses, mut project, mut session, mut out) = (30u64, false, None::<String>, format!("capture-{}", std::process::id()), None::<String>);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--timeout" => {
                i += 1;
                timeout = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(30);
            }
            "--json-responses" => json_responses = true,
            "--json" => {}
            "--project" => {
                i += 1;
                project = args.get(i).cloned();
            }
            "--session" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    session = v.clone();
                }
            }
            "--out" => {
                i += 1;
                out = args.get(i).cloned();
            }
            other if !other.starts_with("--") && url.is_none() => url = Some(other.to_string()),
            other => {
                eprintln!("option inconnue : {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let Some(url) = url else {
        eprintln!("usage : spectra-server capture <url> [--timeout S] [--json-responses] [--project DIR] [--session ID] [--out FICHIER]");
        std::process::exit(2);
    };
    let tools = SpectraTools::new();
    let opts = spectra_cdp::render::RenderOpts { timeout: std::time::Duration::from_secs(timeout.clamp(3, 180)), json_responses };
    let res = tools.render_headless(project, &session, &url, &opts).await;
    let (text, code) = match res {
        Ok(r) => (serde_json::to_string(&r)?, 0),
        Err(e) => {
            let msg = format!("{e:#}");
            let refused = msg.contains("refusé");
            (serde_json::json!({ "schema": "spectra.render/1", "url": url, "error": msg, "refused": refused }).to_string(), if refused { 3 } else { 1 })
        }
    };
    match out {
        Some(path) => std::fs::write(path, &text)?,
        None => println!("{text}"),
    }
    tools.shutdown().await;
    drop(tools);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    std::process::exit(code);
}
