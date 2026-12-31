use crate::budget::{self, Budget, Level};
use crate::params::*;
use crate::recipe;
use crate::scope::{self, AgentInfo, Scoped};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{ServerCapabilities, ServerInfo};
use rmcp::{tool, tool_handler, tool_router, ServerHandler};
use spectra_cdp::effects;
use spectra_cdp::launcher::LaunchMode;
use spectra_cdp::BrowserSession;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Nombre maximum de sessions Chrome simultanées gérées par CE process serveur
/// (tous projets confondus). Protège la machine d'un usage runaway (un agent
/// qui spawn un Chrome par erreur à chaque appel). Volontairement > 1 : le but
/// est aussi de permettre plusieurs navigateurs en parallèle pour simuler du
/// multi-utilisateur (ex: tester une édition collaborative à plusieurs sur un
/// même document). Configurable via la variable d'environnement
/// SPECTRA_MAX_SESSIONS ; 6 est un compromis raisonnable par défaut (RAM d'un
/// Chrome headless ≈ 150-250 Mo, donc jusqu'à ~1.5 Go pour le pire cas).
const DEFAULT_MAX_SESSIONS: usize = 6;

/// Délai (secondes) accordé à une navigation avant de rendre la main avec un contenu partiel
/// (SPECTRA_NAV_TIMEOUT, défaut 20).
fn nav_timeout_s() -> u64 {
    std::env::var("SPECTRA_NAV_TIMEOUT").ok().and_then(|v| v.parse().ok()).filter(|&n: &u64| n >= 3).unwrap_or(20)
}

fn max_sessions() -> usize {
    std::env::var("SPECTRA_MAX_SESSIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n: &usize| n > 0)
        .unwrap_or(DEFAULT_MAX_SESSIONS)
}

/// Durée après laquelle un Chrome pré-chauffé jamais consommé par un vrai
/// browser_launch/browser_navigate est fermé automatiquement (voir
/// `warm_slot` et `spawn_warmup`). Volontairement courte : le pré-chauffage
/// ne vaut la peine que si le premier appel outil arrive dans les toutes
/// premières secondes du handshake MCP: passé ce délai, le gain de latence
/// n'a plus de sens à protéger contre le risque de fuite.
const WARMUP_TTL_SECS: u64 = 20;

/// Point d'entrée de tous les tools MCP Spectra. Garde une session Chrome par
/// clé de projet (un seul serveur peut piloter plusieurs projets en parallèle,
/// chacun avec son propre Chrome/port/profil — voir spectra-cdp::launcher).
/// Réutilise toujours la session existante pour une même clé de projet: un
/// second browser_launch sur le même projet ne spawn jamais de second Chrome.
///
/// Note V2→V3 : un pool de Chrome "pré-chauffé" au démarrage du serveur a
/// d'abord été tenté sans garde-fou (spawn immédiat dès `new()` pour le
/// projet par défaut) puis abandonné — dans les cas où le premier
/// `browser_launch` ciblait un projet différent du cwd, ce Chrome n'était
/// jamais consommé et fuyait indéfiniment tant que le serveur tournait.
/// Repris ici avec un TTL strict (`WARMUP_TTL_SECS`) : le warm-up est fermé
/// automatiquement s'il n'a pas été consommé dans ce délai, bornant le risque
/// de fuite à une fenêtre courte et mesurable plutôt que de le laisser
/// indéfini.
#[derive(Clone)]
pub struct SpectraTools {
    sessions: Arc<Mutex<HashMap<String, Arc<BrowserSession>>>>,
    default_project: Arc<Mutex<Option<String>>>,
    /// Sessions d'agent connues : session → projet (donc Chrome), pid du propriétaire. Les onglets sont
    /// dans la `BrowserSession` du projet ; ce registre dit seulement où chercher.
    agents: Arc<Mutex<HashMap<String, AgentInfo>>>,
    /// Session pré-chauffée pour le cwd du serveur, en attente d'être
    /// consommée par le premier `session_for()` qui matche sa clé de projet.
    /// `None` une fois consommée (déplacée dans `sessions`) ou après
    /// expiration du TTL (fermée par la tâche de fond de `spawn_warmup`).
    warm_slot: Arc<Mutex<Option<(String, Arc<BrowserSession>)>>>,
    tool_router: ToolRouter<Self>,
    /// Jauge de coût et budget de jetons (voir budget.rs).
    budget: Arc<Mutex<Budget>>,
    /// 1 = mode économe (budget ≥ 80 %), lu par les outils de rendu sans verrou.
    frugal: Arc<std::sync::atomic::AtomicBool>,
    /// Enregistrements de recettes en cours (un par projet).
    recorders: crate::rec::Recorders,
}

impl Default for SpectraTools {
    fn default() -> Self {
        Self::new()
    }
}

impl SpectraTools {
    pub fn new() -> Self {
        let tools = Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            default_project: Arc::new(Mutex::new(None)),
            agents: Arc::new(Mutex::new(HashMap::new())),
            warm_slot: Arc::new(Mutex::new(None)),
            tool_router: Self::tool_router(),
            budget: Arc::new(Mutex::new(Budget::from_env())),
            frugal: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            recorders: Arc::new(Mutex::new(HashMap::new())),
        };
        // Pré-chauffage activé PAR DÉFAUT depuis la mesure ci-dessous (opt-out
        // via SPECTRA_PREWARM=0) — inversé par rapport au défaut opt-in
        // historique après avoir mesuré, pas supposé, le vrai compromis :
        //
        //   - Gain pour la session qui utilise vraiment Spectra : latence du
        //     1er browser_launch mesurée à 1741 ms (froid) contre 63 ms (warm)
        //     sur 3 runs comparatifs identiques — ~96% de réduction, pas un
        //     gain marginal.
        //   - Coût pour les sessions qui ne l'utilisent JAMAIS (le vrai risque
        //     documenté ici historiquement) : un pic de RAM temporaire (jusqu'à
        //     ~900 Mo supplémentaires mesurés avec 3 sessions sur des projets
        //     distincts) pendant au plus le TTL de 20s — jamais permanent, le
        //     garde-fou WARMUP_TTL_SECS (déjà en place) le referme tout seul.
        //   - Mesuré après expiration du TTL : RAM finale strictement identique
        //     entre PREWARM=0 et PREWARM=1 (417 vs 418 Mo sur le même scénario
        //     3-sessions) — la fuite redoutée à l'origine de ce défaut opt-in
        //     n'existe plus depuis l'ajout du TTL, seul le défaut n'avait
        //     jamais été révisé en conséquence.
        // DÉSACTIVÉ PAR DÉFAUT (SPECTRA_PREWARM=1 pour l'activer). Chaque session Claude Code, chaque
        // sous-agent démarre son propre serveur MCP : avec le préchauffage, chacun ouvrait un Chrome
        // pendant 20 s même sans jamais toucher au navigateur — d'où une avalanche de fenêtres et un PC
        // qui rame. Le gain (1,7 s sur le premier lancement) ne vaut pas ce coût.
        if std::env::var("SPECTRA_PREWARM").as_deref() == Ok("1") {
            tools.spawn_warmup();
        }
        tools.spawn_gc();
        tools
    }

    /// Lance en tâche de fond le pré-chauffage d'un Chrome pour le cwd du
    /// serveur, sans bloquer le handshake MCP (browser_launch reste
    /// disponible immédiatement même si ce spawn est encore en cours — il
    /// retombera juste sur le chemin normal, sans attendre le warm-up).
    /// Best-effort total : toute erreur ici (Chrome absent, port pris) est
    /// silencieuse, le chemin normal de `session_for` prend le relais.
    /// Actif uniquement si SPECTRA_PREWARM=1 (voir `new`).
    fn spawn_warmup(&self) {
        let warm_slot = self.warm_slot.clone();
        tokio::spawn(async move {
            let cwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| "default".to_string());

            let Ok(session) = BrowserSession::launch_ex(cwd.clone(), LaunchMode::Auto, false, true).await
            else {
                return;
            };

            {
                let mut slot = warm_slot.lock().await;
                *slot = Some((cwd, session));
            }

            tokio::time::sleep(std::time::Duration::from_secs(WARMUP_TTL_SECS)).await;

            // Si toujours présent après le TTL, personne ne l'a consommé —
            // on le retire du slot et on laisse le Drop fermer le Chrome
            // sous-jacent. Si un session_for() l'a déjà consommé entre
            // temps, le slot est à None et cette passe est un no-op: aucune
            // session active n'est jamais touchée par ce nettoyage.
            let mut slot = warm_slot.lock().await;
            if slot.is_some() {
                *slot = None;
            }
        });
    }

    async fn is_recording(&self, project_key: &str) -> bool {
        self.recorders.lock().await.contains_key(project_key)
    }

    /// Ajoute une étape à l'enregistrement en cours de ce projet (sans effet sinon).
    async fn rec_push(&self, project_key: &str, step: crate::rec::Step) {
        let mut g = self.recorders.lock().await;
        if let Some(rec) = g.get_mut(project_key) {
            // la première navigation fixe le point de départ au lieu d'être une étape
            if step.op == "nav" && rec.steps.is_empty() && rec.start_url.is_none() {
                rec.start_url = step.url.clone();
                return;
            }
            rec.push(step);
        }
    }

    async fn resolve_project_key(&self, explicit: Option<String>) -> String {
        if let Some(p) = explicit {
            return p;
        }
        let mut default = self.default_project.lock().await;
        if let Some(p) = default.as_ref() {
            return p.clone();
        }
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "default".to_string());
        *default = Some(cwd.clone());
        cwd
    }

    /// Projet et agent visés par un appel. Sans `session` : session principale, projet par défaut (historique).
    /// Avec `session` : le projet est celui de la session (ou `project` si donné), et le défaut global n'est
    /// JAMAIS modifié — c'est ce qui permettait à un agent de passer sur le Chrome d'un autre.
    async fn resolve_target(&self, project: Option<String>, session: Option<String>) -> anyhow::Result<(String, Option<String>)> {
        let Some(id) = session else {
            return Ok((self.resolve_project_key(project).await, None));
        };
        scope::validate_session_id(&id)?;
        let key = match project {
            Some(p) => p,
            None => {
                let known = self.agents.lock().await.get(&id).map(|i| i.project.clone());
                match known {
                    Some(p) => p,
                    None => match self.default_project.lock().await.clone() {
                        Some(p) => p,
                        None => std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "default".to_string()),
                    },
                }
            }
        };
        self.agents.lock().await.entry(id.clone()).or_insert_with(|| AgentInfo { project: key.clone(), owner_pid: None, created_ms: now_ms() });
        Ok((key, Some(id)))
    }

    async fn session_for(&self, project: Option<String>, session: Option<String>) -> anyhow::Result<Scoped> {
        let (key, agent) = self.resolve_target(project, session).await?;
        let bs = self.session_for_with_options(Some(key), LaunchMode::Auto, false).await?;
        if let Some(a) = &agent {
            bs.begin_agent(a, false).await?;
        }
        Ok(Scoped { session: bs, agent })
    }

    /// Rendu d'une URL pour un appelant qui n'est pas un agent MCP (ligne de commande `spectra-server capture`,
    /// Cortex Web) : Chrome sans fenêtre, session dédiée fermée à la fin.
    pub async fn render_headless(&self, project: Option<String>, session: &str, url: &str, opts: &spectra_cdp::render::RenderOpts) -> anyhow::Result<spectra_cdp::render::RenderResult> {
        let (key, agent) = self.resolve_target(project.or_else(|| Some("spectra-render".to_string())), Some(session.to_string())).await?;
        let bs = self.session_for_with_options(Some(key), LaunchMode::Auto, true).await?;
        let agent_id = agent.clone().unwrap_or_default();
        bs.begin_agent(&agent_id, true).await?;
        let scoped = Scoped { session: bs, agent };
        let res = render_once(&scoped, url, opts).await;
        let _ = self.end_agent_session(&agent_id).await;
        res
    }

    /// Lâche toutes les sessions Chrome de CE process (le dernier à se détacher d'un profil ferme son Chrome).
    pub async fn shutdown(&self) {
        let mut all: Vec<Arc<BrowserSession>> = self.sessions.lock().await.drain().map(|(_, s)| s).collect();
        self.agents.lock().await.clear();
        all.extend(self.warm_slot.lock().await.take().map(|(_, s)| s));
        futures::future::join_all(all.into_iter().map(BrowserSession::close)).await;
    }

    /// Ferme la session d'un agent (onglets, contexte isolé, journaux) et l'oublie. Appel explicite de
    /// fin d'agent : `browser_sessions action=end session=<id>`.
    pub async fn end_agent_session(&self, id: &str) -> anyhow::Result<usize> {
        let info = self.agents.lock().await.remove(id);
        let Some(info) = info else { anyhow::bail!("session inconnue: {id}") };
        let bs = self.sessions.lock().await.get(&info.project).cloned();
        match bs {
            Some(bs) if bs.has_agent(id).await => bs.end_agent(id).await,
            _ => Ok(0),
        }
    }

    /// Ramasse-miettes : ferme les sessions d'agent inactives (SPECTRA_AGENT_IDLE_MIN minutes, défaut 10 ;
    /// 0 = jamais) ou dont le process propriétaire a disparu, et les onglets laissés par des process
    /// morts. Ne touche JAMAIS à la session principale ni aux onglets de l'utilisateur.
    fn spawn_gc(&self) {
        let sessions = self.sessions.clone();
        let agents = self.agents.clone();
        let every = std::env::var("SPECTRA_GC_INTERVAL_S").ok().and_then(|v| v.parse::<u64>().ok()).filter(|&n| n >= 1).unwrap_or(30);
        tokio::spawn(async move {
            let mut pass = 0u64;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(every)).await;
                pass += 1;
                gc_pass(&sessions, &agents, pass % 4 == 0).await;
            }
        });
    }

    /// Comme `session_for`, mais permet de préciser `mode`/`headless` — pris
    /// en compte uniquement si une nouvelle session doit réellement être
    /// spawnée (une session déjà existante, ou le warm-up consommé, gardent
    /// leurs propres options d'origine, on ne relance jamais Chrome pour
    /// changer ces réglages en cours de route).
    ///
    /// Corrige un bug réel : `browser_launch` acceptait `mode`/`headless`
    /// dans son schéma MCP (documentés dans le README) mais ces deux champs
    /// n'étaient jamais lus — `session_for` appelait toujours
    /// `BrowserSession::launch(key, LaunchMode::Auto, false)` en dur, ce qui
    /// signifiait concrètement que `headless=true` n'avait jamais eu d'effet
    /// et que `mode="attach"` strict ne pouvait jamais échouer comme prévu
    /// (vérifié : un Chrome démarrait quand même). Découvert en testant
    /// explicitement ces deux paramètres, jamais vérifiés jusqu'ici.
    async fn session_for_with_options(
        &self,
        project: Option<String>,
        mode: LaunchMode,
        headless: bool,
    ) -> anyhow::Result<Arc<BrowserSession>> {
        let key = self.resolve_project_key(project).await;
        let mut sessions = self.sessions.lock().await;
        if let Some(s) = sessions.get(&key).cloned() {
            if s.is_alive().await {
                s.foreground_once().await;
                return Ok(s);
            }
            // Chrome a été fermé (onglets fermés, crash) : on oublie la session morte et on relance.
            sessions.remove(&key);
        }

        // Consomme le warm-up pré-chauffé s'il correspond à ce projet et n'a
        // pas encore expiré (voir spawn_warmup) — évite de spawn un second
        // Chrome pour la même clé alors qu'un premier tourne déjà en attente.
        {
            let mut warm = self.warm_slot.lock().await;
            if let Some((warm_key, warm_session)) = warm.take() {
                if warm_key == key {
                    warm_session.start_reaper();
                    sessions.insert(key, warm_session.clone());
                    warm_session.foreground_once().await;
                    return Ok(warm_session);
                }
                // Ne correspond pas à ce projet: on le remet en place, une
                // autre requête (ou le TTL) s'en chargera.
                *warm = Some((warm_key, warm_session));
            }
        }

        let limit = max_sessions();
        if sessions.len() >= limit {
            anyhow::bail!(
                "limite de {limit} sessions Chrome simultanées atteinte (projets actifs: {}). \
                 Ferme une session existante avec browser_sessions(action=\"close\", project=\"...\") \
                 avant d'en ouvrir une nouvelle, ou augmente SPECTRA_MAX_SESSIONS si tu as \
                 réellement besoin de plus de navigateurs en parallèle (ex: simuler du multi-utilisateur).",
                sessions.keys().cloned().collect::<Vec<_>>().join(", ")
            );
        }
        let session = BrowserSession::launch(key.clone(), mode, headless).await?;
        session.start_reaper();
        sessions.insert(key, session.clone());
        session.foreground_once().await;
        Ok(session)
    }
}

#[tool_router]
impl SpectraTools {
    #[tool(description = "Lance ou rattache Chrome (fenêtre maximisée, au premier plan). Optionnel : les autres outils s'en chargent.")]
    async fn browser_launch(&self, Parameters(p): Parameters<LaunchParams>) -> String {
        // Un projet explicite devient le nouveau défaut DE CE SERVEUR — utile en
        // usage mono-agent (pas besoin de repréciser project à chaque appel
        // suivant). MAIS chaque tool accepte désormais aussi un paramètre
        // project explicite propre : c'est le seul moyen fiable pour plusieurs
        // agents concurrents de piloter des sessions Chrome distinctes sans se
        // marcher dessus sur ce default_project mutable partagé (bug réel
        // rencontré : 12 agents lancés en parallèle avec des project distincts
        // se retrouvaient tous à contrôler le dernier Chrome lancé, faute de
        // pouvoir repréciser leur project sur les appels post-launch).
        if let (Some(project), None) = (p.project.clone(), p.session.as_ref()) {
            *self.default_project.lock().await = Some(project);
        }
        let mode = match p.mode.as_deref() {
            Some("attach") => LaunchMode::Attach,
            Some("spawn") => LaunchMode::Spawn,
            _ => LaunchMode::Auto,
        };
        let headless = p.headless.unwrap_or(false);
        // Avec `session`, le défaut global n'est pas modifié (voir `resolve_target`).
        let (key, agent) = match self.resolve_target(p.project.clone(), p.session.clone()).await {
            Ok(x) => x,
            Err(e) => return error_json(&e),
        };
        match self.session_for_with_options(Some(key.clone()), mode, headless).await {
            Ok(session) => {
                if let Some(a) = &agent {
                    if let Err(e) = session.begin_agent(a, p.isolated.unwrap_or(false)).await {
                        return error_json(&e);
                    }
                    if let Some(info) = self.agents.lock().await.get_mut(a) {
                        info.owner_pid = p.owner_pid;
                        info.project = key.clone();
                    }
                }
                let pages: Vec<String> = match &agent {
                    Some(_) => session.describe_pages_for(agent.as_deref()).await.into_iter().map(|t| t.id).collect(),
                    None => session.page_ids().await,
                };
                serde_json::json!({
                    "status": "ok",
                    "session": agent,
                    "port": session.port,
                    "headless": session.is_headless(),
                    "profile_dir": session.profile_dir.to_string_lossy(),
                    "attached_existing": session.was_attached_not_spawned(),
                    "pages": pages,
                })
                .to_string()
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "État de la page, texte compact. Refs [eN] STABLES (valables tant que l'élément existe). mode smart (défaut) | full | read ; diff_only ; root_ref = sous-arbre. Pour cibler un élément, browser_find coûte moins.")]
    async fn browser_snapshot(&self, Parameters(p): Parameters<PageScopedParams>) -> String {
        use spectra_cdp::lens::Mode;
        use spectra_cdp::snapshot::{CaptureOpts, DEFAULT_MAX_CHARS};
        let diff = p.diff_only.unwrap_or(false);
        let a11y = p.check_a11y.unwrap_or(false);
        let (mut mode, mut max_chars) = spectra_cdp::snapshot::DetailLevel::parse(p.detail.as_deref()).opts();
        match p.mode.as_deref() {
            Some("full") => mode = Mode::Full,
            Some("read") => mode = Mode::Read,
            Some("smart") => mode = Mode::Smart,
            _ => {}
        }
        if let Some(m) = p.max_chars {
            max_chars = m.clamp(500, 200_000);
        } else if mode == Mode::Smart && p.detail.is_none() {
            max_chars = DEFAULT_MAX_CHARS;
            if self.frugal.load(std::sync::atomic::Ordering::Relaxed) {
                max_chars = 1500;
            }
        }
        let root_ref = p.root_ref.clone();
        self.with_session_and_page(p.project, p.session, p.page_id, move |page| async move {
            let scoped = match root_ref {
                Some(r) => Some(spectra_cdp::resolve_ref(&page, &r).await?),
                None => None,
            };
            spectra_cdp::snapshot::capture_page(&page, &CaptureOpts { mode, max_chars, diff, scoped, a11y }).await
        })
        .await
    }

    #[tool(description = "Ouvre une URL (ou back | forward | reload) et renvoie l'état compact.")]
    async fn browser_navigate(&self, Parameters(p): Parameters<NavigateParams>) -> String {
        use anyhow::Context;
        let url = p.url.clone();
        let wait_networkidle = p.wait_until.as_deref() == Some("networkidle");
        let detail = spectra_cdp::snapshot::DetailLevel::parse(p.detail.as_deref());

        let project_key = self.resolve_project_key(p.project.clone()).await;
        // Politique réseau : refus AVANT d'ouvrir (le garde côté Chrome revérifie chaque redirection).
        if !matches!(url.as_str(), "back" | "forward" | "reload") {
            if let Err(why) = spectra_cdp::netpolicy::global().check(&url).await {
                let ledger = spectra_cdp::ledger::ledger_for(&project_key).await;
                ledger.lock().await.record_error(format!("navigation refusée: {url}"));
                return format!("ERR navigation refusée : {why}");
            }
        }
        spectra_cdp::ledger::ledger_for(&project_key).await.lock().await.record_navigate(url.clone());
        let nav_started = spectra_cdp::console::now_ms();
        let nav_target: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let nav_target_in = nav_target.clone();

        let rec_url = p.url.clone();
        let wall: Arc<Mutex<Option<spectra_cdp::walls::Wall>>> = Arc::new(Mutex::new(None));
        let wall_in = wall.clone();
        let slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let slow_in = slow.clone();
        let out = self.with_session_and_page(p.project.clone(), p.session.clone(), p.page_id.clone(), move |page| async move {
            let slow = slow_in;
            let nav_mark = effects::mark(&page).await;
            *nav_target_in.lock().await = Some(page.target_id().inner().to_string());
            match url.as_str() {
                "back" | "forward" => {
                    let delta = if url == "back" { -1 } else { 1 };
                    page.evaluate(format!("history.go({delta})")).await.ok();
                    spectra_cdp::actions::settle(&page, 2500).await;
                    return spectra_cdp::snapshot::capture_page(&page, &spectra_cdp::snapshot::CaptureOpts::default()).await;
                }
                "reload" => {
                    page.reload().await.with_context(|| "reload a échoué")?;
                }
                _ => {
                    // Délai borné : une page lourde (animations, vidéos) ne fait plus échouer l'outil
                    // après 30 s. Le rendu part avec ce qui est chargé, et le dit.
                    match tokio::time::timeout(std::time::Duration::from_secs(nav_timeout_s()), page.goto(&url)).await {
                        Ok(r) => {
                            r.with_context(|| format!("page.goto({url}) a échoué"))?;
                        }
                        Err(_) => slow.store(true, std::sync::atomic::Ordering::Relaxed),
                    }
                }
            }
            spectra_cdp::snapshot::forget_page(&page).await;
            let _ = tokio::time::timeout(std::time::Duration::from_secs(10), page.wait_for_navigation()).await;
            if wait_networkidle {
                wait_network_idle(&page, 500, 4000).await;
            }
            // Attend que le DOM applicatif ait un contenu substantiel plutôt
            // qu'un sleep fixe: un load CDP ne garantit rien sur l'état d'une
            // SPA React/Vue qui hydrate juste après goto(). Mesuré sur une
            // vraie SPA (Vite+React, cold start): stabilisation vers ~2.6s
            // après goto() — le timeout doit couvrir ce cas sans pour autant
            // pénaliser les pages qui montent vite (elles sortent dès que
            // stable, bien avant le timeout).
            wait_dom_settled(&page, 4000).await;
            // page web encore vide (modules chargés à la demande) : quelques tentatives de plus
            if url.starts_with("http") {
                for _ in 0..4 {
                    let n: i64 = page
                        .evaluate("document.body?document.body.innerText.trim().length:0")
                        .await
                        .ok()
                        .and_then(|v| v.into_value().ok())
                        .unwrap_or(0);
                    if n >= 150 {
                        break;
                    }
                    // page courte mais complète (connexion, confirmation) : du contenu, plus rien en vol, et
                    // pas un contrôle anti-robot qui peut encore se lever seul
                    if short_but_complete(&page, &nav_mark).await {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                    spectra_cdp::actions::settle(&page, 800).await;
                }
            }
            *wall_in.lock().await = spectra_cdp::walls::detect(&page).await;
            let (mode, max_chars) = detail.opts();
            spectra_cdp::snapshot::capture_page(&page, &spectra_cdp::snapshot::CaptureOpts { mode, max_chars, ..Default::default() })
                .await
                .context("capture du snapshot post-navigation a échoué")
        })
        .await;
        if !out.starts_with("ERR") {
            self.rec_push(&project_key, crate::rec::Step { op: "nav".into(), url: Some(rec_url), ..Default::default() }).await;
        }
        let wall_line = wall.lock().await.as_ref().map(|w| w.advice(spectra_cdp::identity::global().is_some()));
        // Redirection ou iframe refusée par le garde réseau pendant cette navigation : on le dit.
        let mut out = out;
        if let Some(t) = nav_target.lock().await.clone() {
            let blocked = spectra_cdp::observers::blocked_since(&t, nav_started);
            if !blocked.is_empty() {
                let lines: Vec<String> = blocked.iter().take(3).map(|b| format!("⛔ bloqué par la politique réseau : {} ({})", b.url, b.reason)).collect();
                out = format!("{}\n{out}", lines.join("\n"));
            }
        }
        if let Some(l) = wall_line.filter(|_| !out.starts_with("ERR")) {
            out = format!("{l}\n{out}");
        }
        if slow.load(std::sync::atomic::Ordering::Relaxed) && !out.starts_with("ERR") {
            return format!("⚠ chargement non terminé après {} s : contenu partiel possible (browser_wait_for ou un nouvel appel pour la suite)\n{out}", nav_timeout_s());
        }
        out
    }

    #[tool(description = "Clique sur une ref ou un libellé exact. Attend l'effet (requêtes comprises) ; renvoie les changements (diff), les erreurs et les onglets ouverts.")]
    async fn browser_click(&self, Parameters(p): Parameters<RefParams>) -> String {
        let diff_only = p.diff_only.unwrap_or(p.detail.is_none());
        self.act_on_ref_named("click", None, p.project, p.session, p.page_id, &p.r#ref, diff_only, |page, backend_id| async move {
            spectra_cdp::actions::click_backend_node(&page, backend_id).await
        })
        .await
    }

    #[tool(description = "Saisit du texte dans [ref] (submit = Entrée). Renvoie les changements.")]
    async fn browser_type(&self, Parameters(p): Parameters<TypeParams>) -> String {
        let text = p.text.clone();
        let submit = p.submit.unwrap_or(false);
        let diff_only = p.diff_only.unwrap_or(p.detail.is_none());
        let rec_text = Some(p.text.clone());
        let rec_submit = submit;
        let rec_key = self.resolve_project_key(p.project.clone()).await;
        let out = self.act_on_ref_named("type", rec_text, p.project, p.session, p.page_id, &p.r#ref, diff_only, move |page, backend_id| async move {
            spectra_cdp::actions::type_into_backend_node(&page, backend_id, &text, submit).await
        })
        .await;
        if rec_submit && out.starts_with("ok") {
            self.rec_push(&rec_key, crate::rec::Step { op: "press".into(), k: Some("Enter".into()), ..Default::default() }).await;
        }
        out
    }

    #[tool(description = "Remplit plusieurs champs en un appel.")]
    async fn browser_fill_form(&self, Parameters(p): Parameters<FillFormParams>) -> String {
        let page_id = p.page_id.clone();
        let diff_only = p.diff_only.unwrap_or(p.detail.is_none());
        let fields: Vec<spectra_cdp::params_types::FieldValue> = p
            .fields
            .into_iter()
            .map(|f| spectra_cdp::params_types::FieldValue { r#ref: f.r#ref, value: f.value })
            .collect();
        let project_key = self.resolve_project_key(p.project.clone()).await;
        let recording = self.is_recording(&project_key).await;
        match self.session_for(p.project, p.session).await {
            Ok(session) => {
                let result = session
                    .with_page(page_id.as_deref(), move |page| async move {
                        // cibles AVANT de remplir (les refs peuvent changer ensuite)
                        let mut targets = Vec::new();
                        if recording {
                            for f in &fields {
                                targets.push((crate::rec::target_for_field(&page, &f.r#ref).await, f.value.clone()));
                            }
                        }
                        spectra_cdp::actions::fill_form(&page, &fields, diff_only).await.map(|t| (t, targets))
                    })
                    .await;
                match result {
                    Ok((text, targets)) => {
                        if text.starts_with("ok") {
                            for (t, v) in targets {
                                if let Some(t) = t {
                                    self.rec_push(&project_key, crate::rec::Step { op: "fill".into(), t: Some(t), v: Some(v), ..Default::default() }).await;
                                }
                            }
                        }
                        text
                    }
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Choisit une option d'une liste déroulante.")]
    async fn browser_select_option(&self, Parameters(p): Parameters<SelectOptionParams>) -> String {
        let value = p.value.clone();
        let diff_only = p.diff_only.unwrap_or(p.detail.is_none());
        self.act_on_ref_named("select", Some(p.value.clone()), p.project, p.session, p.page_id, &p.r#ref, diff_only, move |page, backend_id| async move {
            spectra_cdp::actions::select_option_backend_node(&page, backend_id, &value).await
        })
        .await
    }

    #[tool(description = "Survole [ref] (menus, infobulles).")]
    async fn browser_hover(&self, Parameters(p): Parameters<RefParams>) -> String {
        let diff_only = p.diff_only.unwrap_or(p.detail.is_none());
        self.act_on_ref_named("hover", None, p.project, p.session, p.page_id, &p.r#ref, diff_only, |page, backend_id| async move {
            spectra_cdp::actions::hover_backend_node(&page, backend_id).await
        })
        .await
    }

    #[tool(description = "Image JPEG réduite (~1 000 jetons). Réservé au jugement visuel (mise en page, couleurs) ; sinon snapshot/find.")]
    async fn browser_screenshot(&self, Parameters(p): Parameters<ScreenshotParams>) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        use rmcp::model::{CallToolResult, Content};
        let full_page = p.full_page.unwrap_or(false);
        let png = p.format.as_deref() == Some("png");
        let max_width = p.max_width.unwrap_or(1024).clamp(256, 2560);
        let quality = p.quality.unwrap_or(60);
        let r = p.r#ref.clone();
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return Ok(CallToolResult::error(vec![Content::text(error_json(&e))])),
        };
        let res = session
            .with_page(p.page_id.as_deref(), move |page| async move {
                spectra_cdp::actions::screenshot(&page, r.as_deref(), full_page, max_width, quality, png).await
            })
            .await;
        Ok(match res {
            Ok(shot) => CallToolResult::success(vec![
                Content::image(shot.b64, shot.mime),
                Content::text(format!("{}x{}", shot.width, shot.height)),
            ]),
            Err(e) => CallToolResult::error(vec![Content::text(error_json(&e))]),
        })
    }

    #[tool(description = "Cherche dans TOUTE la page (liens du texte compris) : ≤ 8 lignes [ref rôle nom] ‹contexte›. Mots de rôle acceptés : « bouton enregistrer », « champ email ». Le moins cher pour cibler.")]
    async fn browser_find(&self, Parameters(p): Parameters<FindParams>) -> String {
        let q = p.query.clone();
        let limit = p.limit.unwrap_or(8);
        let role = p.role.clone();
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let res = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        spectra_cdp::snapshot::find_in_page(&page, &q, limit, role.as_deref()).await
                    })
                    .await;
                res.unwrap_or_else(|e| error_json(&e))
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Texte lisible du contenu principal (articles, docs, tableaux), paginé (offset). Sans refs.")]
    async fn browser_read(&self, Parameters(p): Parameters<ReadParams>) -> String {
        let r = p.r#ref.clone();
        let offset = p.offset.unwrap_or(0);
        let max_chars = p.max_chars.unwrap_or(4000).clamp(500, 100_000);
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let res = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        let scoped = match r {
                            Some(r) => Some(spectra_cdp::resolve_ref(&page, &r).await?),
                            None => None,
                        };
                        spectra_cdp::snapshot::read_page(&page, scoped, offset, max_chars).await
                    })
                    .await;
                res.unwrap_or_else(|e| error_json(&e))
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Appuie une touche ou combinaison (Enter, Escape, Tab, Control+a…), avec focus optionnel sur [ref].")]
    async fn browser_press(&self, Parameters(p): Parameters<PressParams>) -> String {
        let key = p.key.clone();
        let r = p.r#ref.clone();
        let diff = p.diff_only.unwrap_or(true);
        let pk = self.resolve_project_key(p.project.clone()).await;
        let key_rec = p.key.clone();
        let out = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let res = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        let mark = effects::mark(&page).await;
                        spectra_cdp::actions::press_key(&page, &key, r.as_deref()).await?;
                        effects::settle(&page, &mark).await;
                        let snap = spectra_cdp::snapshot::capture_with_diff(&page, diff).await?;
                        let fx = effects::collect(&page, &mark).await.to_text();
                        Ok((format!("ok press {key}\n{}{fx}", snap.to_text()), page.target_id().inner().to_string()))
                    })
                    .await;
                match res {
                    Ok((text, opener)) => text + &session.popup_lines(&opener).await,
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        };
        if out.starts_with("ok") {
            self.rec_push(&pk, crate::rec::Step { op: "press".into(), k: Some(key_rec), ..Default::default() }).await;
        }
        out
    }

    #[tool(description = "Fait défiler (down|up|top|bottom, amount px) ou amène [ref] dans la vue. Renvoie y/max.")]
    async fn browser_scroll(&self, Parameters(p): Parameters<ScrollParams>) -> String {
        let dir = p.direction.clone().unwrap_or_else(|| "down".to_string());
        let amount = p.amount;
        let r = p.r#ref.clone();
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let res = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        let pos = spectra_cdp::actions::scroll(&page, &dir, amount, r.as_deref()).await?;
                        Ok(format!("ok scroll {pos}"))
                    })
                    .await;
                res.unwrap_or_else(|e| error_json(&e))
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Attend un texte ou une ref visible (timeout_ms), puis renvoie les changements.")]
    async fn browser_wait_for(&self, Parameters(p): Parameters<WaitForParams>) -> String {
        let timeout_ms = p.timeout_ms.unwrap_or(5000);
        let text = p.text.clone();
        let rec_text = p.text.clone();
        let pk = self.resolve_project_key(p.project.clone()).await;
        let r#ref = p.r#ref.clone();
        let out = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let result = session
                    .with_page(p.page_id.as_deref(), |page| async move {
                        spectra_cdp::actions::wait_for(&page, text.as_deref(), r#ref.as_deref(), timeout_ms).await
                    })
                    .await;
                match result {
                    Ok(v) => v,
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        };
        if let (true, Some(t)) = (out.starts_with("ok"), rec_text) {
            self.rec_push(&pk, crate::rec::Step { op: "wait".into(), v: Some(t), ..Default::default() }).await;
        }
        out
    }

    #[tool(description = "Console dédupliquée avec piles structurées (level error|warning|all).")]
    async fn browser_console_messages(&self, Parameters(p): Parameters<ConsoleMessagesParams>) -> String {
        let level = match p.level.as_deref() {
            Some("error") => Some(spectra_cdp::console::ConsoleLevel::Error),
            Some("warning") => Some(spectra_cdp::console::ConsoleLevel::Warning),
            _ => None,
        };
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let result = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        let messages = match spectra_cdp::observers::console_buffer_for(&page).await {
                            Some(buf) => buf.lock().await.messages(level, p.since_ts),
                            None => Vec::new(),
                        };
                        let url = page.url().await.ok().flatten().unwrap_or_default();
                        Ok(serde_json::json!({ "schema": "spectra.console/1", "page": { "url": url }, "messages": messages }))
                    })
                    .await;
                match result {
                    Ok(v) => v.to_string(),
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Requêtes réseau groupées par domaine/statut (status_filter 4xx|5xx).")]
    async fn browser_network_requests(&self, Parameters(p): Parameters<NetworkRequestsParams>) -> String {
        let filter = spectra_cdp::network::StatusFilter::parse(p.status_filter.as_deref());
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let result = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        let groups = match spectra_cdp::observers::network_buffer_for(&page).await {
                            Some(buf) => buf.lock().await.grouped(filter),
                            None => Vec::new(),
                        };
                        Ok(serde_json::json!({ "groups": groups }))
                    })
                    .await;
                match result {
                    Ok(v) => v.to_string(),
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Détail d'une requête réseau (request_id).")]
    async fn browser_network_request_detail(&self, Parameters(p): Parameters<NetworkRequestDetailParams>) -> String {
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let result = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        let record = match spectra_cdp::observers::network_buffer_for(&page).await {
                            Some(buf) => buf.lock().await.get(&p.request_id).cloned(),
                            None => None,
                        };
                        match record {
                            Some(r) => Ok(serde_json::to_value(r)?),
                            None => Ok(serde_json::json!({ "error": "request_id inconnu ou expiré" })),
                        }
                    })
                    .await;
                match result {
                    Ok(v) => v.to_string(),
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Exécute du JavaScript dans la page, renvoie la valeur.")]
    async fn browser_evaluate(&self, Parameters(p): Parameters<EvaluateParams>) -> String {
        let expr = p.expression.clone();
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let result = session
                    .with_page(p.page_id.as_deref(), |page| async move {
                        spectra_cdp::actions::evaluate(&page, &expr).await
                    })
                    .await;
                match result {
                    Ok(v) => v,
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Onglets : list | new | close | select | clean (ferme tous sauf l'actif). * = actif, v = visible, f = au focus, z = en veille (réveillé à l'usage).")]
    async fn browser_tabs(&self, Parameters(p): Parameters<TabsParams>) -> String {
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };
        let note = match p.action.as_str() {
            "new" => {
                let url = p.url.as_deref().unwrap_or("about:blank");
                match spectra_cdp::netpolicy::global().check(url).await {
                    Err(why) => Err(anyhow::anyhow!("navigation refusée : {why}")),
                    Ok(()) => session.new_page_ex(url, p.isolated.unwrap_or(false), false).await.map(|id| format!("ouvert {id}")),
                }
            }
            "close" => match &p.page_id {
                Some(id) => session.close_page(id).await.map(|_| format!("fermé {id}")),
                None => Err(anyhow::anyhow!("action=close nécessite page_id")),
            },
            "select" => match &p.page_id {
                Some(id) => session.select_page(id).await.map(|_| format!("sélectionné {id}")),
                None => Err(anyhow::anyhow!("action=select nécessite page_id")),
            },
            "clean" => {
                let n = session.clean_tabs().await;
                Ok(format!("{n} onglet(s) fermé(s), l'onglet actif est gardé"))
            }
            _ => Ok(String::new()),
        };
        match note {
            Ok(note) => {
                let mut lines = Vec::new();
                if !note.is_empty() {
                    lines.push(format!("ok {note}"));
                }
                for t in session.describe_pages().await {
                    let flags = format!("{}{}{}", if t.visible { "v" } else { "-" }, if t.focused { "f" } else { "-" }, if t.frozen { "z" } else { "-" });
                    lines.push(format!("{} {} {} {} — {}", if t.active { "*" } else { " " }, t.id, flags, if t.title.is_empty() { "(sans titre)" } else { &t.title }, t.url));
                }
                lines.join("\n")
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Audit accessibilité + performance : note /100, défauts avec refs, LCP/CLS/poids/DOM. a11y=false ou perf=false pour n'en garder qu'un.")]
    async fn browser_audit(&self, Parameters(p): Parameters<AuditParams>) -> String {
        let o = spectra_cdp::audit::AuditOpts { a11y: p.a11y.unwrap_or(true), perf: p.perf.unwrap_or(true) };
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let res = session
                    .with_page(p.page_id.as_deref(), move |page| async move { spectra_cdp::audit::audit_page(&page, &o).await })
                    .await;
                match res {
                    Ok(r) => r.text,
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "D'où vient cet élément ? fichier:ligne (React dev), composants, code selon Cortex. Avec ref ou text.")]
    async fn browser_source(&self, Parameters(p): Parameters<SourceParams>) -> String {
        let project_dir = self.resolve_project_key(p.project.clone()).await;
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };
        let r = p.r#ref.clone();
        let text = p.text.clone();
        let found = session
            .with_page(p.page_id.as_deref(), move |page| async move {
                let Some(r) = r else {
                    return Ok((String::new(), spectra_cdp::source::SourceHints::default()));
                };
                let bid = spectra_cdp::resolve_ref(&page, &r).await?;
                let hints = spectra_cdp::source::hints_of(&page, bid).await?;
                let nodes = spectra_cdp::snapshot::fetch_nodes(&page).await?;
                let target = page.target_id().inner().to_string();
                let mut refs = spectra_cdp::refs::take(&target).await;
                let d = spectra_cdp::lens::describe(&nodes, &mut refs, bid).unwrap_or_else(|| format!("[{r}]"));
                spectra_cdp::refs::put(&target, refs).await;
                Ok((d, hints))
            })
            .await;
        match found {
            Ok((element, hints)) => {
                if element.is_empty() && text.is_none() {
                    return "ERR donne une ref ou un text".to_string();
                }
                let code = crate::cortex::lookup(&project_dir, &hints, text.as_deref()).await;
                let el = if element.is_empty() { format!("texte \"{}\"", text.clone().unwrap_or_default()) } else { element };
                crate::cortex::format_answer(&project_dir, &el, &hints, &code)
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Régression visuelle : baseline | compare (texte court ; image avant|après seulement s'il y a un écart) | accept | list. ref = un élément ; data-spectra-ignore masque une zone.")]
    async fn browser_visual(&self, Parameters(p): Parameters<VisualParams>) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        use rmcp::model::{CallToolResult, Content};
        let project_dir = self.resolve_project_key(p.project.clone()).await;
        let action = p.action.clone().unwrap_or_else(|| "compare".to_string());
        if action == "list" {
            let names = spectra_cdp::visual::list(&project_dir);
            return Ok(CallToolResult::success(vec![Content::text(if names.is_empty() { "aucune référence".to_string() } else { names.join("\n") })]));
        }
        let name = p.name.clone().unwrap_or_else(|| "page".to_string());
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return Ok(CallToolResult::error(vec![Content::text(error_json(&e))])),
        };
        let (r, full, tol, ign) = (p.r#ref.clone(), p.full_page.unwrap_or(false), p.tolerance.unwrap_or(18.0), p.ignore_refs.clone().unwrap_or_default());
        let act = action.clone();
        let res = session
            .with_page(p.page_id.as_deref(), move |page| async move {
                let o = spectra_cdp::visual::VisualOpts { project_dir: &project_dir, name: &name, r#ref: r.as_deref(), full_page: full, tolerance: tol, ignore_refs: ign };
                match act.as_str() {
                    "baseline" | "accept" => spectra_cdp::visual::baseline(&page, &o).await.map(|t| (t, None)),
                    _ => spectra_cdp::visual::compare_with_baseline(&page, &o).await.map(|v| (v.text, v.jpeg)),
                }
            })
            .await;
        Ok(match res {
            Ok((text, jpeg)) => {
                let mut parts = vec![Content::text(text)];
                if let Some(bytes) = jpeg {
                    parts.push(Content::image(base64_encode(&bytes), "image/jpeg"));
                }
                CallToolResult::success(parts)
            }
            Err(e) => CallToolResult::error(vec![Content::text(error_json(&e))]),
        })
    }

    #[tool(description = "Parcours rejouables sans jetons : record → stop, run, list, show, delete, expect | expect_not (texte qui ne doit PAS apparaître). Aucun secret écrit ({{password}} via args ou SPECTRA_TEST_PASSWORD).")]
    async fn browser_recipe(&self, Parameters(p): Parameters<RecipeParams>) -> String {
        let project_dir = self.resolve_project_key(p.project.clone()).await;
        let name = p.name.clone().unwrap_or_default();
        match p.action.as_str() {
            "list" => {
                let l = crate::rec::list(&project_dir);
                if l.is_empty() {
                    return "aucune recette (browser_recipe action=record name=…)".to_string();
                }
                l.into_iter().map(|(n, c, d)| format!("{n} — {c} étape(s){}", if d.is_empty() { String::new() } else { format!(" · {d}") })).collect::<Vec<_>>().join("\n")
            }
            "show" => match crate::rec::load(&project_dir, &name) {
                Ok(r) => crate::rec::show(&r),
                Err(e) => error_json(&e),
            },
            "delete" => match crate::rec::delete(&project_dir, &name) {
                Ok(()) => format!("ok recette « {name} » supprimée"),
                Err(e) => error_json(&e),
            },
            "record" => {
                if name.trim().is_empty() {
                    return "ERR record nécessite name".to_string();
                }
                if self.is_recording(&project_dir).await {
                    return "ERR un enregistrement est déjà en cours (browser_recipe action=stop)".to_string();
                }
                let session = match self.session_for(p.project.clone(), p.session.clone()).await {
                    Ok(s) => s,
                    Err(e) => return error_json(&e),
                };
                let got = session
                    .with_page(p.page_id.as_deref(), |page| async move {
                        let url = page.url().await.ok().flatten().unwrap_or_default();
                        Ok((page, url))
                    })
                    .await;
                let (page, url) = match got {
                    Ok(x) => x,
                    Err(e) => return error_json(&e),
                };
                let start = (!url.is_empty() && url != "about:blank").then(|| url.clone());
                let mut rec = crate::rec::Recording::new(&name, start.clone());
                rec.description = p.description.clone().unwrap_or_default();
                rec.poll = Some(crate::rec::spawn_user_poll(self.recorders.clone(), project_dir.clone(), page));
                self.recorders.lock().await.insert(project_dir, rec);
                format!("ok enregistrement « {name} » démarré (départ : {}). Fais le parcours (toi ou l'agent), puis browser_recipe action=stop.", start.unwrap_or_else(|| "page vide".into()))
            }
            "expect" | "expect_not" => {
                let Some(t) = p.text.clone() else { return "ERR expect nécessite text".to_string() };
                if !self.is_recording(&project_dir).await {
                    return "ERR pas d'enregistrement en cours".to_string();
                }
                let op = if p.action == "expect_not" { "expect_not" } else { "expect" };
                self.rec_push(&project_dir, crate::rec::Step { op: op.into(), v: Some(t.clone()), ..Default::default() }).await;
                format!("ok vérification « {t} » ajoutée ({})", if op == "expect" { "doit apparaître" } else { "ne doit PAS apparaître" })
            }
            "stop" => {
                // laisse la tâche d'écoute lire les derniers gestes de l'utilisateur
                tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                let Some(rec) = self.recorders.lock().await.remove(&project_dir) else {
                    return "ERR pas d'enregistrement en cours".to_string();
                };
                let mut recipe = rec.finish(&p.vars.clone().unwrap_or_default());
                if !name.trim().is_empty() {
                    recipe.name = name.clone();
                }
                if recipe.steps.is_empty() {
                    return "ERR aucune étape enregistrée (rien n'a été fait pendant l'enregistrement)".to_string();
                }
                match crate::rec::save(&project_dir, &recipe) {
                    Ok(path) => format!("ok recette enregistrée → {}\n{}", path.display(), crate::rec::show(&recipe)),
                    Err(e) => error_json(&e),
                }
            }
            "run" => {
                let session = match self.session_for(p.project.clone(), p.session.clone()).await {
                    Ok(s) => s,
                    Err(e) => return error_json(&e),
                };
                match crate::rec::run_full(&session, &project_dir, &name, &p.args.clone().unwrap_or_default(), p.page_id.as_deref()).await {
                    Ok((rep, extras)) => {
                        let mut t = rep.text();
                        if !extras.is_empty() {
                            t.push('\n');
                            t.push_str(&extras);
                        }
                        t
                    }
                    Err(e) => error_json(&e),
                }
            }
            other => format!("ERR action inconnue « {other} » (record, stop, run, list, show, delete, expect, expect_not)"),
        }
    }

    #[tool(description = "Recettes en parallèle (onglets d'un seul Chrome) : setup, names, parallel. Une ligne par réussite ; échecs détaillés (étape, proches, erreurs, code probable).")]
    async fn browser_suite(&self, Parameters(p): Parameters<SuiteParams>) -> String {
        let project_dir = self.resolve_project_key(p.project.clone()).await;
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };
        let args = p.args.clone().unwrap_or_default();
        let setup = p.setup.clone().filter(|s| !s.trim().is_empty());
        let mut names: Vec<String> = match &p.names {
            Some(n) if !n.is_empty() => n.clone(),
            _ => crate::rec::list(&project_dir).into_iter().map(|(n, _, _)| n).collect(),
        };
        if let Some(s) = &setup {
            names.retain(|n| n != s);
        }
        if names.is_empty() && setup.is_none() {
            return "ERR aucune recette (browser_recipe action=record name=…)".to_string();
        }
        let started = std::time::Instant::now();
        let previous = session.active_page().await;
        let mut lines: Vec<String> = Vec::new();
        let (mut ok, mut ko) = (0usize, 0usize);

        // 1. setup : dans un onglet à lui, SANS le fermer ensuite (la session — cookies — reste)
        if let Some(s) = &setup {
            match crate::rec::run_full(&session, &project_dir, s, &args, p.page_id.as_deref()).await {
                Ok((rep, extras)) => {
                    if rep.passed() {
                        lines.push(format!("✓ {} (setup) {} étapes · {:.1} s", s, rep.done, rep.ms as f64 / 1000.0));
                    } else {
                        let mut t = format!("✗ {}", rep.text());
                        if !extras.is_empty() {
                            t.push('\n');
                            t.push_str(&extras);
                        }
                        return format!("suite interrompue : le setup a échoué\n{t}");
                    }
                }
                Err(e) => return format!("suite interrompue : setup « {s} » : {}", error_json(&e)),
            }
        }

        // 2. recettes en parallèle
        let parallel = p.parallel.unwrap_or(3).clamp(1, 6);
        let timeout_s = p.timeout_s.unwrap_or(120).clamp(10, 900);
        let keep_failed = p.keep_failed.unwrap_or(1).min(4);
        let isolated = p.isolated.unwrap_or(false);
        let sem = Arc::new(tokio::sync::Semaphore::new(parallel));
        let mut handles = Vec::new();
        for name in names.clone() {
            let (sem, session, dir, args) = (sem.clone(), session.clone(), project_dir.clone(), args.clone());
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire().await;
                let page_id = match session.new_page_ex("about:blank", isolated, true).await {
                    Ok(id) => id,
                    Err(e) => return (name, Err(e), None),
                };
                let res = match tokio::time::timeout(std::time::Duration::from_secs(timeout_s), crate::rec::run_full(&session, &dir, &name, &args, Some(&page_id))).await {
                    Ok(r) => r,
                    Err(_) => {
                        let _ = session.close_page(&page_id).await;
                        return (name, Err(anyhow::anyhow!("délai dépassé ({timeout_s} s) : onglet fermé")), None);
                    }
                };
                let passed = res.as_ref().map(|(r, _)| r.passed()).unwrap_or(false);
                if passed {
                    let _ = session.close_page(&page_id).await;
                    (name, res, None)
                } else {
                    (name, res, Some(page_id))
                }
            }));
        }
        let mut kept: Vec<String> = Vec::new();
        for h in handles {
            match h.await {
                Ok((name, Ok((rep, extras)), keep)) => {
                    if rep.passed() {
                        ok += 1;
                        let mut l = format!("✓ {} {} étapes · {:.1} s", name, rep.done, rep.ms as f64 / 1000.0);
                        if !rep.healed.is_empty() {
                            l.push_str(&format!(" · ~{} cible(s) réparée(s)", rep.healed.len()));
                        }
                        if !extras.is_empty() {
                            l.push_str(&format!("\n    {}", extras.replace('\n', "\n    ")));
                        }
                        lines.push(l);
                    } else {
                        ko += 1;
                        let mut t = format!("✗ {}", rep.text().replace('\n', "\n    "));
                        if !extras.is_empty() {
                            t.push_str(&format!("\n    {}", extras.replace('\n', "\n    ")));
                        }
                        lines.push(t);
                        if let Some(id) = keep {
                            // Seuls les premiers onglets en échec restent ouverts pour inspection :
                            // les autres sont fermés (le rapport garde l'étape et la cause).
                            if kept.len() < keep_failed {
                                kept.push(format!("{name} → {id}"));
                            } else {
                                let _ = session.close_page(&id).await;
                            }
                        }
                    }
                }
                Ok((name, Err(e), _)) => {
                    ko += 1;
                    lines.push(format!("✗ {name} : {}", error_json(&e).trim_start_matches("ERR ")));
                }
                Err(e) => {
                    ko += 1;
                    lines.push(format!("✗ tâche interrompue : {e}"));
                }
            }
        }
        if let Some(prev) = previous {
            let _ = session.select_page(&prev).await;
        }
        let total = ok + ko + usize::from(setup.is_some());
        let mut out = format!(
            "suite : {} recette(s) en {:.1} s (parallèle {parallel}) — {} ok, {} échec(s)",
            total,
            started.elapsed().as_secs_f64(),
            ok + usize::from(setup.is_some()),
            ko
        );
        for l in lines {
            out.push('\n');
            out.push_str(&l);
        }
        if !kept.is_empty() {
            out.push_str(&format!("\nonglets gardés ouverts pour inspection : {}", kept.join(", ")));
        }
        out
    }

    #[tool(description = "Jauge de coût : status | set (max_tokens) | reset | off. Avec limite : jauge dans chaque réponse, rendus raccourcis dès 80 %.")]
    async fn browser_budget(&self, Parameters(p): Parameters<BudgetParams>) -> String {
        let mut b = self.budget.lock().await;
        match p.action.as_deref().unwrap_or("status") {
            "set" => match p.max_tokens {
                Some(m) if m >= 200 => {
                    b.limit = Some(m);
                    format!("ok limite {m} jetons\n{}", b.report())
                }
                _ => "ERR set nécessite max_tokens (≥ 200)".to_string(),
            },
            "off" => {
                b.limit = None;
                self.frugal.store(false, std::sync::atomic::Ordering::Relaxed);
                format!("ok sans limite\n{}", b.report())
            }
            "reset" => {
                b.reset();
                self.frugal.store(false, std::sync::atomic::Ordering::Relaxed);
                format!("ok compteurs remis à zéro\n{}", b.report())
            }
            _ => b.report(),
        }
    }

    #[tool(description = "Mode copilote : sélection, champ actif, dernier clic de l'utilisateur (refs prêtes), onglets. Pour « ici », « ce champ ».")]
    async fn browser_context(&self, Parameters(p): Parameters<ContextParams>) -> String {
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };
        let page_ctx = session
            .with_page(p.page_id.as_deref(), |page| async move { spectra_cdp::snapshot::context_page(&page).await })
            .await;
        let mut out = match page_ctx {
            Ok(t) => t,
            Err(e) => return error_json(&e),
        };
        let tabs = session.describe_pages().await;
        if tabs.len() > 1 {
            out.push_str("\nonglets:");
            for t in tabs {
                out.push_str(&format!("\n{} {} {}", if t.active { "*" } else { " " }, t.id, if t.title.is_empty() { t.url.clone() } else { t.title.clone() }));
            }
        }
        out
    }

    #[tool(description = "Injecte des fichiers dans un <input type=file> (ref de l'input lui-même, jamais du bouton qui l'ouvre).")]
    async fn browser_file_upload(&self, Parameters(p): Parameters<FileUploadParams>) -> String {
        let paths = p.paths.clone();
        self.act_on_ref_named("upload", None, p.project, p.session, p.page_id, &p.r#ref, false, move |page, backend_id| async move {
            spectra_cdp::actions::upload_files(&page, backend_id, &paths).await
        })
        .await
    }

    #[tool(description = "export | import des cookies et du stockage : évite de rejouer un login à chaque session.")]
    async fn browser_storage_state(&self, Parameters(p): Parameters<StorageStateParams>) -> String {
        let action = p.action.clone();
        let state = p.state.clone();
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let result = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        match action.as_str() {
                            "export" => spectra_cdp::actions::export_storage_state(&page).await,
                            "import" => {
                                let state = state.ok_or_else(|| anyhow::anyhow!("action=\"import\" nécessite le paramètre state"))?;
                                spectra_cdp::actions::import_storage_state(&page, &state).await
                            }
                            other => anyhow::bail!("action inconnue: '{other}' (attendu: export, import)"),
                        }
                    })
                    .await;
                match result {
                    Ok(v) => v.to_string(),
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Glisser-déposer de from_ref vers to_ref (listes, kanban).")]
    async fn browser_drag(&self, Parameters(p): Parameters<DragParams>) -> String {
        let from_ref = p.from_ref.clone();
        let to_ref = p.to_ref.clone();
        let steps = p.steps.unwrap_or(5);
        let diff_only = p.diff_only.unwrap_or(false);
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let result = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        spectra_cdp::actions::drag_and_drop(&page, &from_ref, &to_ref, steps, diff_only).await
                    })
                    .await;
                match result {
                    Ok(v) => v.to_string(),
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Exécute une recipe .mjs du projet (.spectra/recipes/).")]
    async fn browser_run_recipe(&self, Parameters(p): Parameters<RunRecipeParams>) -> String {
        // nom vérifié AVANT d'ouvrir Chrome : un nom refusé ne doit rien lancer
        if let Err(e) = spectra_cdp::names::validate_name(&p.recipe) {
            return error_json(&anyhow::anyhow!("nom de recette invalide: {e}"));
        }
        match self.session_for(Some(p.project.clone()), p.session.clone()).await {
            Ok(session) => match recipe::run(&session, &p.project, &p.recipe, p.args.clone()).await {
                Ok(v) => v.to_string(),
                Err(e) => error_json(&e),
            },
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Sessions : list | end (ferme ta session) | close | close_all | gc.")]
    async fn browser_sessions(&self, Parameters(p): Parameters<SessionsParams>) -> String {
        match p.action.as_str() {
            "end" => {
                let Some(id) = p.session.clone() else {
                    return error_json(&anyhow::anyhow!("action=\"end\" nécessite session"));
                };
                match self.end_agent_session(&id).await {
                    Ok(n) => serde_json::json!({ "ended": id, "tabs_closed": n, "tracked": spectra_cdp::session::tracked_counts().await }).to_string(),
                    Err(e) => error_json(&e),
                }
            }
            "gc" => {
                let report = gc_pass(&self.sessions, &self.agents, true).await;
                serde_json::json!({ "agents_closed": report.0, "orphan_tabs_closed": report.1 }).to_string()
            }
            "close" => {
                let Some(project) = p.project.clone() else {
                    return error_json(&anyhow::anyhow!("action=\"close\" nécessite project"));
                };
                let mut sessions = self.sessions.lock().await;
                match sessions.remove(&project) {
                    Some(s) => {
                        s.close().await;
                        self.agents.lock().await.retain(|_, i| i.project != project);
                        serde_json::json!({ "closed": project }).to_string()
                    }
                    None => error_json(&anyhow::anyhow!("aucune session active pour le projet '{project}'")),
                }
            }
            "close_all" => {
                let mut sessions = self.sessions.lock().await;
                let (mut closed, open): (Vec<String>, Vec<Arc<BrowserSession>>) = sessions.drain().unzip();
                futures::future::join_all(open.into_iter().map(BrowserSession::close)).await;
                self.agents.lock().await.clear();
                // Le warm-up pré-chauffé (s'il n'a pas encore été consommé)
                // est un Chrome vivant comme les autres — close_all doit
                // aussi le fermer, sinon il pourrait survivre à une demande
                // explicite de tout arrêter.
                let mut warm = self.warm_slot.lock().await;
                if let Some((warm_key, s)) = warm.take() {
                    s.close().await;
                    closed.push(format!("{warm_key} (warm-up)"));
                }
                serde_json::json!({ "closed": closed, "count": closed.len() }).to_string()
            }
            _ => {
                let sessions: Vec<(String, Arc<BrowserSession>)> = self.sessions.lock().await.iter().map(|(k, s)| (k.clone(), s.clone())).collect();
                let mut list = Vec::new();
                for (k, s) in &sessions {
                    list.push(serde_json::json!({ "project": k, "port": s.port, "agents": s.agent_summaries().await }));
                }
                if let Some((warm_key, warm_session)) = self.warm_slot.lock().await.as_ref() {
                    list.push(serde_json::json!({
                        "project": warm_key,
                        "port": warm_session.port,
                        "warm_up_pending": true,
                    }));
                }
                serde_json::json!({ "active_sessions": list, "max_sessions": max_sessions(), "tracked": spectra_cdp::session::tracked_counts().await }).to_string()
            }
        }
    }

    #[tool(description = "Journal de la session (navigations, actions, erreurs) en rapport.")]
    async fn browser_report(&self, Parameters(p): Parameters<ReportParams>) -> String {
        let project_key = self.resolve_project_key(p.project.clone()).await;
        let ledger = spectra_cdp::ledger::ledger_for(&project_key).await;
        let ledger = ledger.lock().await;
        let events = ledger.events_since(p.since_ts);

        let mut navigations = 0u32;
        let mut actions_ok = 0u32;
        let mut actions_failed = 0u32;
        let mut dialogs = 0u32;
        let mut errors: Vec<&spectra_cdp::ledger::LedgerEvent> = Vec::new();

        for e in &events {
            match e {
                spectra_cdp::ledger::LedgerEvent::Navigate { .. } => navigations += 1,
                spectra_cdp::ledger::LedgerEvent::Action { ok, .. } => {
                    if *ok {
                        actions_ok += 1;
                    } else {
                        actions_failed += 1;
                    }
                }
                spectra_cdp::ledger::LedgerEvent::Error { .. } => errors.push(e),
                spectra_cdp::ledger::LedgerEvent::Dialog { .. } => dialogs += 1,
            }
        }

        serde_json::json!({
            "project": project_key,
            "summary": {
                "navigations": navigations,
                "actions_ok": actions_ok,
                "actions_failed": actions_failed,
                "dialogs": dialogs,
                "errors": errors.len(),
            },
            "events": events,
        })
        .to_string()
    }

    #[tool(description = "Dialogue JS en attente (confirm/prompt/beforeunload) : status | accept | dismiss. Jamais accepté d'office.")]
    async fn browser_dialog(&self, Parameters(p): Parameters<DialogParams>) -> String {
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };
        let page = match session.session.page_in(session.agent(), p.page_id.as_deref()).await {
            Ok(pg) => pg,
            Err(e) => return error_json(&e),
        };
        let target = page.target_id().inner().to_string();
        let project_key = self.resolve_project_key(p.project.clone()).await;
        match p.action.as_deref().unwrap_or("status") {
            a @ ("accept" | "dismiss") => match spectra_cdp::dialogs::resolve(&page, a == "accept", p.text.clone()).await {
                Ok(rec) => {
                    spectra_cdp::ledger::ledger_for(&project_key).await.lock().await.record_dialog(rec.kind.clone(), rec.message.clone(), rec.resolution.clone());
                    serde_json::json!({ "schema": "spectra.dialog/1", "resolved": rec }).to_string()
                }
                Err(e) => error_json(&e),
            },
            _ => serde_json::json!({
                "schema": "spectra.dialog/1",
                "pending": spectra_cdp::dialogs::pending(&target),
                "history": spectra_cdp::dialogs::history(&target),
            })
            .to_string(),
        }
    }

    #[tool(description = "Attend le rechargement à chaud (Vite/webpack) après une édition : update | full-reload | error | timeout.")]
    async fn browser_hmr(&self, Parameters(p): Parameters<HmrParams>) -> String {
        let timeout = std::time::Duration::from_millis(p.timeout_ms.unwrap_or(8000).clamp(200, 120_000));
        let since = p.since_ts;
        match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(session) => {
                let res = session
                    .with_page(p.page_id.as_deref(), move |page| async move {
                        let target = page.target_id().inner().to_string();
                        let buf = spectra_cdp::hmr::buffer_for(&target);
                        let mark = spectra_cdp::console::now_ms();
                        let out = spectra_cdp::hmr::wait(&buf, since, timeout).await;
                        let mut errors: Vec<serde_json::Value> = Vec::new();
                        if matches!(out.result.as_str(), "update" | "full-reload") {
                            if out.result == "full-reload" {
                                let _ = tokio::time::timeout(std::time::Duration::from_secs(8), page.wait_for_navigation()).await;
                            }
                            wait_dom_settled(&page, 2500).await;
                            let from = out.events.iter().map(|e| e.ts).min().unwrap_or(mark).min(mark);
                            if let Some(b) = spectra_cdp::observers::console_buffer_for(&page).await {
                                for m in b.lock().await.messages(Some(spectra_cdp::console::ConsoleLevel::Error), Some(from)).into_iter().take(5) {
                                    errors.push(serde_json::json!({ "text": m.text.chars().take(300).collect::<String>(), "location": m.location, "kind": m.kind }));
                                }
                            }
                        }
                        let mut v = serde_json::to_value(&out)?;
                        v["console_errors"] = serde_json::Value::Array(errors);
                        Ok(v)
                    })
                    .await;
                match res {
                    Ok(v) => v.to_string(),
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Rejoue une recette, écrit un dossier de preuves (captures avant/après, erreurs, requêtes en échec, pass/fail).")]
    async fn browser_prove(&self, Parameters(p): Parameters<ProveParams>) -> String {
        let project_dir = self.resolve_project_key(p.project.clone()).await;
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };
        match crate::proof::run_proof(&session, &project_dir, &p.name, &p.args.clone().unwrap_or_default(), p.page_id.as_deref(), p.label.as_deref()).await {
            Ok(rep) => {
                // réponse courte : le détail est dans proof.json
                serde_json::json!({
                    "schema": rep.schema,
                    "result": rep.result,
                    "recipe": rep.recipe,
                    "steps": format!("{}/{}", rep.steps_done, rep.steps_total),
                    "failure": rep.failure,
                    "console_errors": rep.console_errors.len(),
                    "failed_requests": rep.failed_requests.len(),
                    "blocked_requests": rep.blocked_requests.len(),
                    "dir": rep.dir,
                    "report": rep.report,
                    "final_screenshot": rep.final_screenshot,
                })
                .to_string()
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Revue de design d'après ton profil de style JSON (largeurs, clair/sombre, mesures) : constats par gravité.")]
    async fn browser_design_review(&self, Parameters(p): Parameters<DesignParams>) -> String {
        let project_dir = self.resolve_project_key(p.project.clone()).await;
        let profile = match spectra_cdp::design::StyleProfile::load(std::path::Path::new(&p.profile)) {
            Ok(x) => x,
            Err(e) => return error_json(&e),
        };
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };
        let out_dir = std::path::PathBuf::from(&project_dir).join(".spectra").join("design").join(format!("revue-{}", spectra_cdp::console::now_ms()));
        let report_file = out_dir.join("review.json");
        let opts = spectra_cdp::design::ReviewOpts {
            out_dir: out_dir.clone(),
            widths: p.widths.clone(),
            themes: p.themes.clone(),
            save_screenshots: p.screenshots.unwrap_or(true),
            max_findings: p.max_findings.unwrap_or(40),
        };
        let res = session
            .with_page(p.page_id.as_deref(), move |page| async move { spectra_cdp::design::review_page(&page, &profile, &opts).await })
            .await;
        match res {
            Ok(review) => {
                let text = spectra_cdp::design::to_text(&review);
                let _ = std::fs::create_dir_all(&out_dir);
                match serde_json::to_string_pretty(&review).map(|j| std::fs::write(&report_file, j)) {
                    Ok(Ok(())) => format!("{text}\nrapport JSON : {}", report_file.display()),
                    _ => text,
                }
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Rend une URL avec JavaScript (contexte isolé, réseau interne refusé) : HTML final dans un fichier.")]
    async fn browser_render(&self, Parameters(p): Parameters<RenderParams>) -> String {
        let project_dir = self.resolve_project_key(p.project.clone()).await;
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };
        let opts = spectra_cdp::render::RenderOpts {
            timeout: std::time::Duration::from_secs(p.timeout_s.unwrap_or(30).clamp(3, 180)),
            json_responses: p.json_responses.unwrap_or(false),
        };
        let res = render_once(&session, &p.url, &opts).await;
        match res {
            Ok(r) => {
                let dir = std::path::PathBuf::from(&project_dir).join(".spectra").join("render");
                let _ = std::fs::create_dir_all(&dir);
                let path = dir.join(format!("rendu-{}.json", spectra_cdp::console::now_ms()));
                if let Err(e) = std::fs::write(&path, serde_json::to_string(&r).unwrap_or_default()) {
                    return error_json(&anyhow::anyhow!("écriture de {} : {e}", path.display()));
                }
                serde_json::json!({
                    "schema": r.schema,
                    "final_url": r.final_url,
                    "status": r.status,
                    "title": r.title,
                    "html_bytes": r.html.len(),
                    "text_excerpt": r.text.chars().take(1500).collect::<String>(),
                    "responses": r.responses.len(),
                    "blocked": r.blocked,
                    "console_errors": r.console_errors,
                    "truncated": r.truncated,
                    "file": path.to_string_lossy(),
                })
                .to_string()
            }
            Err(e) => error_json(&e),
        }
    }

    #[tool(description = "Enchaîne click/type/select_option/hover/press sans aller-retour ; renvoie le diff final. Les refs restent valables entre les étapes.")]
    async fn browser_act_sequence(&self, Parameters(p): Parameters<ActSequenceParams>) -> String {
        let project_key = self.resolve_project_key(p.project.clone()).await;
        let session = match self.session_for(p.project.clone(), p.session.clone()).await {
            Ok(s) => s,
            Err(e) => return error_json(&e),
        };

        let mut completed = Vec::new();
        let mut blocked_at: Option<serde_json::Value> = None;
        let page_id = p.page_id.clone();
        let start = match session.with_page(page_id.as_deref(), |page| async move { Ok(effects::mark(&page).await) }).await {
            Ok(m) => m,
            Err(e) => return error_json(&e),
        };

        for (idx, action) in p.actions.iter().enumerate() {
            let label = action.label.clone().unwrap_or_else(|| format!("step_{idx}"));
            let skip_on_error = action.on_error.as_deref() == Some("skip_and_continue");

            let want_loc = self.is_recording(&project_key).await && !matches!(action.op.as_str(), "press" | "wait");
            let result = session
                .with_page(page_id.as_deref(), {
                    let action = action.clone_for_exec();
                    move |page| async move {
                        let id = if matches!(action.op.as_str(), "press" | "wait") { 0 } else { sequence_target(&page, &action, idx > 0).await? };
                        let loc = if want_loc {
                            crate::rec::locator_for(&page, id).await
                        } else {
                            None
                        };
                        exec_sequence_action(&page, &action, id).await.map(|_| loc)
                    }
                })
                .await;

            match result {
                Ok(loc) => {
                    let op = match action.op.as_str() {
                        "click" => Some("click"),
                        "type" => Some("fill"),
                        "select_option" => Some("select"),
                        "hover" => Some("hover"),
                        "press" => Some("press"),
                        _ => None,
                    };
                    if let Some(op) = op {
                        if op == "press" {
                            self.rec_push(&project_key, crate::rec::Step { op: "press".into(), k: action.value.clone(), ..Default::default() }).await;
                        } else if let Some(t) = loc {
                            self.rec_push(&project_key, crate::rec::Step { op: op.into(), t: Some(t), v: action.value.clone(), ..Default::default() }).await;
                        }
                    }
                    completed.push(serde_json::json!({ "index": idx, "label": label, "result": "ok" }));
                }
                Err(e) => {
                    let ledger = spectra_cdp::ledger::ledger_for(&project_key).await;
                    ledger.lock().await.record_error(format!("act_sequence[{idx}] {label}: {e}"));
                    if skip_on_error {
                        completed.push(
                            serde_json::json!({ "index": idx, "label": label, "result": "skipped", "error": e.to_string() }),
                        );
                        continue;
                    }
                    blocked_at = Some(
                        serde_json::json!({ "index": idx, "label": label, "reason": e.to_string() }),
                    );
                    break;
                }
            }
        }

        let mut out = String::new();
        let n_ok = completed.len();
        match &blocked_at {
            Some(b) => out.push_str(&format!("ERR étape {} bloquée : {} ({} ok avant)\n", b["index"], b["reason"].as_str().unwrap_or(""), n_ok)),
            None => out.push_str(&format!("ok {n_ok} étapes\n")),
        }
        let skipped: Vec<String> = completed
            .iter()
            .filter(|c| c["result"] == "skipped")
            .map(|c| format!("{}: {}", c["label"].as_str().unwrap_or(""), c["error"].as_str().unwrap_or("")))
            .collect();
        if !skipped.is_empty() {
            out.push_str(&format!("ignorées: {}\n", skipped.join("; ")));
        }
        let diff = p.diff_only.unwrap_or(true);
        let snapshot = session
            .with_page(page_id.as_deref(), move |page| async move {
                effects::settle(&page, &start).await;
                let snap = spectra_cdp::snapshot::capture_with_diff(&page, diff).await?;
                Ok((snap, effects::collect(&page, &start).await.to_text(), page.target_id().inner().to_string()))
            })
            .await;
        if let Ok((snap, fx, opener)) = snapshot {
            out.push_str(&snap.to_text());
            out.push_str(&fx);
            out.push_str(&session.popup_lines(&opener).await);
        }
        out
    }
}

impl SequenceAction {
    fn clone_for_exec(&self) -> SequenceActionExec {
        SequenceActionExec {
            op: self.op.clone(),
            r#ref: self.r#ref.clone(),
            value: self.value.clone(),
        }
    }
}

struct SequenceActionExec {
    op: String,
    r#ref: String,
    value: Option<String>,
}

/// Durée pendant laquelle une étape attend l'apparition de sa cible (ou de son texte).
const SEQUENCE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Cible d'une étape. Un libellé peut désigner un élément que l'étape précédente fait apparaître : on
/// l'attend. Une ref inconnue ou un libellé ambigu échouent tout de suite, attendre n'y changerait rien.
async fn sequence_target(page: &chromiumoxide::page::Page, action: &SequenceActionExec, patient: bool) -> anyhow::Result<i64> {
    let roles = match action.op.as_str() {
        "type" => spectra_cdp::TEXT_ROLES,
        "select_option" => spectra_cdp::SELECT_ROLES,
        _ => &[],
    };
    let end = tokio::time::Instant::now() + SEQUENCE_WAIT;
    loop {
        match spectra_cdp::resolve_target(page, &action.r#ref, roles).await {
            Err(e) if patient && e.to_string().starts_with("introuvable") && tokio::time::Instant::now() < end => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            r => return r,
        }
    }
}

async fn exec_sequence_action(page: &chromiumoxide::page::Page, action: &SequenceActionExec, backend_id: i64) -> anyhow::Result<()> {
    let mark = effects::mark(page).await;
    run_sequence_action(page, action, backend_id).await?;
    // une saisie ou un survol ne change pas d'écran : pas d'attente entre deux champs
    if matches!(action.op.as_str(), "click" | "press" | "select_option") {
        effects::settle(page, &mark).await;
    }
    Ok(())
}

async fn run_sequence_action(page: &chromiumoxide::page::Page, action: &SequenceActionExec, backend_id: i64) -> anyhow::Result<()> {
    if action.op == "wait" {
        let text = action.value.clone().unwrap_or_default();
        anyhow::ensure!(!text.trim().is_empty(), "wait nécessite value (texte attendu)");
        let end = tokio::time::Instant::now() + SEQUENCE_WAIT;
        while !spectra_cdp::actions::text_visible(page, &text).await {
            anyhow::ensure!(tokio::time::Instant::now() < end, "texte « {text} » absent après {} s", SEQUENCE_WAIT.as_secs());
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        return Ok(());
    }
    if action.op == "press" {
        let key = action.value.clone().unwrap_or_default();
        let focus = if action.r#ref.trim().is_empty() { None } else { Some(action.r#ref.as_str()) };
        return spectra_cdp::actions::press_key(page, &key, focus).await;
    }
    match action.op.as_str() {
        "click" => spectra_cdp::actions::click_backend_node(page, backend_id).await,
        "hover" => spectra_cdp::actions::hover_backend_node(page, backend_id).await,
        "type" => {
            let value = action.value.clone().unwrap_or_default();
            spectra_cdp::actions::type_into_backend_node(page, backend_id, &value, false).await
        }
        "select_option" => {
            let value = action.value.clone().unwrap_or_default();
            spectra_cdp::actions::select_option_backend_node(page, backend_id, &value).await
        }
        other => anyhow::bail!("opération inconnue: '{other}' (click, type, select_option, hover, press, wait)"),
    }
}

impl ServerHandler for SpectraTools {
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        let name = request.name.to_string();
        if !crate::toolset::enabled(&name) {
            return Err(rmcp::ErrorData::invalid_params(format!("{name} est désactivé par SPECTRA_TOOLS"), None));
        }
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let mut res = self.tool_router.call(tcc).await?;
        // coût de cette réponse
        let (mut chars, mut images) = (0usize, 0usize);
        for c in &res.content {
            if let Some(t) = c.as_text() {
                chars += t.text.chars().count();
            } else {
                images += 1;
            }
        }
        let this_call = budget::tokens_of(chars, images);
        let show_cost = std::env::var("SPECTRA_COST").as_deref() == Ok("1");
        let (footer, level) = {
            let mut b = self.budget.lock().await;
            b.charge(&name, this_call);
            (b.footer(this_call, show_cost), b.level())
        };
        self.frugal.store(level != Level::Ok, std::sync::atomic::Ordering::Relaxed);
        if !footer.is_empty() {
            if let Some(last) = res.content.iter_mut().rev().find(|c| c.as_text().is_some()) {
                if let Some(t) = last.as_text() {
                    let merged = format!("{}{}", t.text, footer);
                    *last = rmcp::model::Content::text(merged);
                }
            } else {
                res.content.push(rmcp::model::Content::text(footer.trim_start().to_string()));
            }
        }
        Ok(res)
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        Ok(rmcp::model::ListToolsResult { tools: crate::toolset::listed(self.tool_router.list_all()), meta: None, next_cursor: None })
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.tool_router.get(name).cloned()
    }

    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            // sans cela, le serveur s'annonce sous le nom et la version de la bibliothèque rmcp
            server_info: rmcp::model::Implementation { name: "spectra".into(), version: env!("CARGO_PKG_VERSION").into(), ..Default::default() },
            instructions: Some(
                "Spectra pilote Chrome (CDP). Économie de jetons : (1) browser_find pour cibler un élément, \
                 browser_snapshot pour l'état général, browser_read pour lire un article ; (2) les refs [eN] sont \
                 STABLES : une ref reste valable après une action, inutile de reprendre un snapshot ; (3) les actions \
                 renvoient seulement les changements (diff) ; (4) les actions acceptent un LIBELLÉ exact à la place d'une ref (« Valider »), sans find préalable ; browser_act_sequence \
                 joue un parcours entier en un appel, y compris sur des éléments qui n'apparaissent qu'en route ; ⚠ signale ce qu'une action a cassé ; \
                 (5) browser_screenshot seulement pour juger le visuel ; (6) formulaires/QCM : browser_fill_form accepte des LIBELLÉS (« Prénom », « Question > Option ») sans refs ; (7) browser_context dit où en est l'utilisateur (sélection, champ actif, dernier clic). PLUSIEURS AGENTS : passe `session=<ton id>` à browser_launch puis à chaque outil (tes onglets à toi seul) et termine par browser_sessions action=end ; un confirm/prompt/beforeunload n'est jamais accepté d'office : browser_dialog. Le réseau interne (localhost, 10/8, 192.168/16, 169.254/16, file:) est refusé sauf liste du propriétaire (SPECTRA_ALLOW_HOSTS)."
                    .into(),
            ),
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
}

impl SpectraTools {
    async fn with_session_and_page<F, Fut>(&self, project: Option<String>, session: Option<String>, page_id: Option<String>, f: F) -> String
    where
        F: FnOnce(chromiumoxide::page::Page) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<spectra_cdp::Snapshot>>,
    {
        match self.session_for(project, session).await {
            Ok(session) => {
                let result = session.with_page(page_id.as_deref(), f).await;
                match result {
                    Ok(snapshot) => snapshot.to_text(),
                    Err(e) => error_json(&e),
                }
            }
            Err(e) => error_json(&e),
        }
    }

    async fn act_on_ref_named<F, Fut>(
        &self,
        op_name: &str,
        rec_value: Option<String>,
        project: Option<String>,
        session: Option<String>,
        page_id: Option<String>,
        r: &str,
        diff_only: bool,
        f: F,
    ) -> String
    where
        F: FnOnce(chromiumoxide::page::Page, i64) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<()>>,
    {
        let r_for_page = r.to_string();
        let r_for_ledger = r.to_string();
        let op_name = op_name.to_string();
        let project_key = self.resolve_project_key(project.clone()).await;
        let recording = self.is_recording(&project_key).await;
        let op_for_closure = op_name.clone();
        let roles: &'static [&'static str] = match op_name.as_str() {
            "type" => spectra_cdp::TEXT_ROLES,
            "select" => spectra_cdp::SELECT_ROLES,
            _ => &[],
        };
        match self.session_for(project, session).await {
            Ok(session) => {
                let result = session
                    .with_page(page_id.as_deref(), move |page| async move {
                        let backend_id = spectra_cdp::resolve_target(&page, &r_for_page, roles).await?;
                        // localisateur AVANT l'action (le clic peut faire disparaître l'élément)
                        let loc = if recording { crate::rec::locator_for(&page, backend_id).await } else { None };
                        let mark = effects::mark(&page).await;
                        f(page.clone(), backend_id).await?;
                        effects::settle(&page, &mark).await;
                        let mut snap = spectra_cdp::snapshot::capture_with_diff(&page, diff_only).await?;
                        // animation ou requête qui répond après coup : « aucun changement » est
                        // revérifié une fois, sinon l'effet serait attribué à l'action suivante
                        if diff_only && snap.is_diff && snap.text.starts_with("= aucun") && matches!(op_for_closure.as_str(), "click" | "type" | "select") {
                            effects::wait_change(&page, 450).await;
                            effects::settle(&page, &mark).await;
                            let again = spectra_cdp::snapshot::capture_with_diff(&page, true).await?;
                            if !again.text.starts_with("= aucun") {
                                snap = again;
                            }
                        }
                        let fx = effects::collect(&page, &mark).await.to_text();
                        Ok((snap, loc, fx, page.target_id().inner().to_string()))
                    })
                    .await;
                let ledger = spectra_cdp::ledger::ledger_for(&project_key).await;
                match result {
                    Ok((snapshot, loc, fx, opener)) => {
                        ledger.lock().await.record_action(op_name.clone(), r_for_ledger.clone(), true);
                        if let Some(t) = loc {
                            let op = match op_name.as_str() {
                                "click" => Some("click"),
                                "type" => Some("fill"),
                                "select" => Some("select"),
                                "hover" => Some("hover"),
                                _ => None,
                            };
                            if let Some(op) = op {
                                self.rec_push(&project_key, crate::rec::Step { op: op.into(), t: Some(t), v: rec_value, ..Default::default() }).await;
                            }
                        }
                        let tabs = session.popup_lines(&opener).await;
                        format!("ok {op_name} {r_for_ledger}\n{}{fx}{tabs}", snapshot.to_text())
                    }
                    Err(e) => {
                        ledger.lock().await.record_error(e.to_string());
                        error_json(&e)
                    }
                }
            }
            Err(e) => error_json(&e),
        }
    }
}

fn error_json(e: &anyhow::Error) -> String {
    let chain: Vec<String> = e.chain().map(|c| c.to_string()).collect();
    format!("ERR {}", chain.join(" <- "))
}

/// Contenu présent, document chargé et plus aucune requête de données ou de code en vol, deux fois de suite.
async fn short_but_complete(page: &chromiumoxide::page::Page, mark: &effects::Mark) -> bool {
    let js = "document.readyState==='complete'&&!!document.body&&(document.body.innerText.trim().length>0||!!document.body.querySelector('input,button,select,textarea,img,svg,canvas,video'))";
    for _ in 0..2 {
        let ready: bool = page.evaluate(js).await.ok().and_then(|v| v.into_value().ok()).unwrap_or(false);
        if !ready || !effects::collect_pending(page, mark).await.is_empty() {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    }
    spectra_cdp::walls::detect(page).await.is_none()
}

/// Attend que le contenu du DOM se stabilise (deux mesures consécutives de
/// la taille du texte visible donnent le même résultat) plutôt qu'un sleep
/// fixe — s'adapte aux pages qui montent vite (SSR/statique) comme à celles
/// qui prennent du temps (SPA lourde). Borné par `timeout_ms` pour ne jamais
/// bloquer indéfiniment sur une page dont le contenu change en continu.
/// Attend que le contenu du DOM se stabilise (deux mesures consécutives
/// identiques) plutôt qu'un sleep fixe. Poll borné côté Rust avec un budget
/// temps strict via `tokio::time::timeout` sur CHAQUE appel `evaluate` — une
/// première version utilisant un `MutationObserver` + `awaitPromise: true`
/// côté page s'est bloquée indéfiniment en pratique (>2 minutes observées),
/// probablement une interaction mal comprise entre le timeout CDP et le
/// polling interne de chromiumoxide ; ce risque de blocage total du serveur
/// est inacceptable, donc abandonné au profit de cette version plus simple
/// et dont chaque round-trip est individuellement borné.
async fn wait_dom_settled(page: &chromiumoxide::page::Page, timeout_ms: u64) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    // 40ms plutôt que les 80ms de la V8 (elle-même déjà réduite depuis 150ms
    // d'origine) : même principe, granularité encore plus fine sur la "queue"
    // de latence après stabilisation réelle du DOM. `stable_streak >= 2`
    // reste le garde-fou inchangé contre un DOM encore en mouvement — un
    // intervalle plus court ne change que la vitesse à laquelle on détecte la
    // stabilité, jamais le critère de stabilité lui-même.
    let poll_interval = std::time::Duration::from_millis(40);
    let eval_timeout = std::time::Duration::from_millis(800);
    let mut last_len: Option<i64> = None;
    let mut stable_streak = 0u32;

    while tokio::time::Instant::now() < deadline {
        // champs et images comptent : une page sans texte n'est pas une page vide
        let eval = tokio::time::timeout(
            eval_timeout,
            page.evaluate("document.body ? document.body.innerText.length + document.body.querySelectorAll('input,button,select,textarea,img,svg,canvas,video,iframe').length : 0"),
        )
        .await;

        let len = match eval {
            Ok(Ok(r)) => r.value().cloned().and_then(|v| v.as_i64()).unwrap_or(0),
            _ => 0,
        };

        if Some(len) == last_len && len > 0 {
            stable_streak += 1;
            if stable_streak >= 2 {
                return;
            }
        } else {
            stable_streak = 0;
        }
        last_len = Some(len);
        tokio::time::sleep(poll_interval).await;
    }
}

/// Équivalent du `networkidle` de Playwright: attend que le nombre de
/// requêtes en cours (vues mais sans statut/échec encore enregistré) reste
/// à zéro pendant `quiet_ms` d'affilée, borné par `timeout_ms` — pour ne
/// jamais bloquer indéfiniment sur un site avec du polling/websocket actif.
async fn wait_network_idle(page: &chromiumoxide::page::Page, quiet_ms: u64, timeout_ms: u64) {
    let Some(buf) = spectra_cdp::observers::network_buffer_for(page).await else { return };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let poll_interval = std::time::Duration::from_millis(100);
    let mut quiet_for = 0u64;

    while tokio::time::Instant::now() < deadline {
        let pending = buf.lock().await.pending_count();
        if pending == 0 {
            quiet_for += poll_interval.as_millis() as u64;
            if quiet_for >= quiet_ms {
                return;
            }
        } else {
            quiet_for = 0;
        }
        tokio::time::sleep(poll_interval).await;
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18 & 63) as usize] as char);
        out.push(T[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6 & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Délai d'inactivité (ms) avant fermeture d'une session d'agent. `SPECTRA_AGENT_IDLE_MIN` (minutes, accepte
/// les décimales ; défaut 10 ; 0 = jamais).
fn agent_idle_ms() -> u64 {
    let m: f64 = std::env::var("SPECTRA_AGENT_IDLE_MIN").ok().and_then(|v| v.trim().replace(',', ".").parse().ok()).unwrap_or(10.0);
    if m <= 0.0 {
        0
    } else {
        (m * 60_000.0) as u64
    }
}

fn pid_alive(pid: u32) -> bool {
    spectra_cdp::launcher::process_alive(&pid.to_string())
}

/// Une passe du ramasse-miettes. Rend (sessions d'agent fermées, onglets orphelins fermés).
async fn gc_pass(sessions: &Arc<Mutex<HashMap<String, Arc<BrowserSession>>>>, agents: &Arc<Mutex<HashMap<String, AgentInfo>>>, sweep: bool) -> (usize, usize) {
    let idle = agent_idle_ms();
    let all: Vec<(String, Arc<BrowserSession>)> = sessions.lock().await.iter().map(|(k, s)| (k.clone(), s.clone())).collect();
    let (mut closed_agents, mut closed_tabs) = (0usize, 0usize);
    for (project, bs) in all {
        let mut doomed: Vec<String> = if idle > 0 { bs.idle_agents(idle).await } else { Vec::new() };
        let infos: Vec<(String, Option<u32>)> = agents.lock().await.iter().filter(|(_, i)| i.project == project).map(|(k, i)| (k.clone(), i.owner_pid)).collect();
        for (id, pid) in infos {
            if let Some(pid) = pid {
                if !doomed.contains(&id) && !pid_alive(pid) {
                    doomed.push(id);
                }
            }
        }
        for id in doomed {
            if bs.has_agent(&id).await && bs.end_agent(&id).await.is_ok() {
                closed_agents += 1;
            }
            agents.lock().await.remove(&id);
        }
        if sweep {
            closed_tabs += bs.sweep_orphans().await;
        }
    }
    (closed_agents, closed_tabs)
}

/// Rend une URL dans un onglet jetable : contexte isolé, garde réseau complet, fermé ensuite.
pub async fn render_once(session: &Scoped, url: &str, opts: &spectra_cdp::render::RenderOpts) -> anyhow::Result<spectra_cdp::render::RenderResult> {
    // refus AVANT d'ouvrir un onglet
    spectra_cdp::netpolicy::global().check(url).await.map_err(|why| anyhow::anyhow!("rendu refusé : {why}"))?;
    let id = session.new_page_ex("about:blank", true, true).await?;
    let result = session
        .with_page(Some(&id), |page| {
            let opts = opts.clone();
            let url = url.to_string();
            async move { spectra_cdp::render::capture(&page, &url, &opts).await }
        })
        .await;
    let _ = session.close_page(&id).await;
    result
}
