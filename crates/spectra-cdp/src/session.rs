use crate::launcher::{self, launch_or_attach_ex, LaunchMode, LaunchOutcome};
use anyhow::{Context, Result};
use chromiumoxide::browser::Browser;
use chromiumoxide::page::Page;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Une session Chrome pour un projet donné : possède un Browser (toujours
/// obtenu via `connect()`, jamais `launch()` — voir launcher.rs) et garde le
/// registre des pages ouvertes. Les refs de snapshot et les buffers
/// console/réseau vivent dans des registres globaux indexés par target_id de
/// page (voir refs.rs/console.rs/network.rs) plutôt qu'ici, pour rester
/// accessibles depuis snapshot.rs/actions.rs sans avoir à faire transiter la
/// session à travers chaque fonction.
///
/// Plusieurs `BrowserSession` (dans des process spectra-server.exe distincts,
/// un par session Claude Code) peuvent être attachées au MÊME Chrome partagé
/// (même projet → même port dérivé). Le Drop ne tue Chrome que si c'est la
/// DERNIÈRE session active sur ce profil (registre fichier géré par
/// launcher::register_active_session / deregister_session_and_check_last) —
/// jamais uniquement parce que CETTE session se termine, pour qu'un crash
/// d'une session n'emporte jamais les autres sessions encore attachées.
pub struct BrowserSession {
    pub project_key: String,
    pub port: u16,
    pub profile_dir: PathBuf,
    /// true si CE process a techniquement spawn Chrome (vs. attaché à une
    /// instance déjà tournante) — purement informatif désormais (affiché à
    /// l'utilisateur via `attached_existing`), n'a plus d'impact sur la
    /// responsabilité de nettoyage (voir le registre de sessions).
    owns_process: bool,
    ws_url: String,
    _frame_guard: Option<crate::frame_guard::Guard>,
    driver: Mutex<Browser>,
    pages: Mutex<HashMap<String, Page>>,
    active_page_id: Mutex<Option<String>>,
    headless: bool,
    foregrounded: std::sync::atomic::AtomicBool,
    /// Dernière action de l'agent (ms epoch) : tant qu'elle est récente, le
    /// régulateur de fluidité laisse la page à plein régime.
    last_activity: Arc<AtomicU64>,
    last_sync: AtomicU64,
    /// Contextes isolés (cookies séparés) ouverts par cette session : page_id → contexte.
    contexts: Mutex<HashMap<String, chromiumoxide::cdp::browser_protocol::browser::BrowserContextId>>,
    owner_cache: std::sync::Mutex<HashMap<u32, (bool, std::time::Instant)>>,
    /// Dernier usage de chaque onglet (ms epoch) : sert à la mise en veille et au plafond d'onglets.
    last_use: std::sync::Mutex<HashMap<String, u64>>,
    /// Onglets mis en veille (cycle de vie « frozen ») : plus de timers ni de rendu, donc ~0 % de processeur.
    frozen: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Sessions d'agent (voir `AgentSlot`) : agent_id → onglets attitrés, contexte isolé, dernière activité.
    agents: Mutex<HashMap<String, AgentSlot>>,
    /// Onglets créés par Spectra lui-même (jamais ceux de l'utilisateur) : seuls fermables d'office.
    opened: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Onglets ouverts par une page et déjà annoncés à l'agent.
    announced: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// Espace d'un agent dans un Chrome partagé : ses onglets (et seulement eux), son onglet actif à lui,
/// éventuellement un contexte de navigation isolé (cookies et stockage séparés de tous les autres).
/// Un agent n'agit jamais sur l'onglet actif d'un autre agent ni sur ceux de l'utilisateur.
#[derive(Debug, Default)]
pub struct AgentSlot {
    pub pages: std::collections::HashSet<String>,
    pub active: Option<String>,
    pub ctx: Option<chromiumoxide::cdp::browser_protocol::browser::BrowserContextId>,
    pub created_ms: u64,
    pub last_activity_ms: u64,
}

/// Résumé d'une session d'agent (diagnostic, `browser_sessions list`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct AgentSummary {
    pub session: String,
    pub tabs: usize,
    pub isolated: bool,
    pub idle_s: u64,
}

/// Libère tout ce que Spectra garde pour une page (journaux console/réseau, refs, dernier rendu, dialogues,
/// journal HMR) : à appeler dès qu'un onglet disparaît, sinon ces registres globaux grossissent sans fin.
pub async fn release_page_state(target: &str) {
    crate::observers::forget(target).await;
    crate::snapshot::release_target(target).await;
    crate::dialogs::forget(target);
    crate::hmr::forget(target);
}

/// Compteurs des registres par page (preuve de non-fuite dans les tests et `browser_sessions list`).
pub async fn tracked_counts() -> serde_json::Value {
    serde_json::json!({
        "observers": crate::observers::tracked_pages().await,
        "refs": crate::refs::tracked_pages().await,
        "snapshots": crate::snapshot::tracked_pages().await,
        "dialogs": crate::dialogs::tracked_pages(),
        "hmr": crate::hmr::tracked_pages(),
    })
}

const HELPER_JS: &str = include_str!("helper.js");

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Plafond d'onglets ouverts par une session (SPECTRA_MAX_TABS, défaut 8) : au-delà, les plus anciens
/// onglets inactifs sont fermés. Un agent ou une suite qui oublie de fermer ses onglets ne fait plus
/// grossir Chrome sans limite.
fn max_tabs() -> usize {
    std::env::var("SPECTRA_MAX_TABS").ok().and_then(|v| v.parse().ok()).filter(|&n: &usize| n >= 2).unwrap_or(8)
}

/// Secondes d'inactivité avant la mise en veille d'un onglet qui n'est pas l'actif
/// (SPECTRA_FREEZE_S, défaut 45 ; 0 = jamais).
fn freeze_after_ms() -> u64 {
    std::env::var("SPECTRA_FREEZE_S").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(45) * 1000
}

/// Fluidité en arrière-plan (images/s). 0 = désactivé. Défaut 5.
fn background_fps() -> u32 {
    std::env::var("SPECTRA_BG_FPS").ok().and_then(|v| v.parse().ok()).unwrap_or(5)
}

/// Pose le script d'aide (régulateur + mémoire des interactions) sur les
/// prochains documents ET sur le document courant.
/// Langue de navigation annoncée aux sites (en-tête Accept-Language, navigator.language,
/// Intl). Sans cela, Chrome annonce « en-US » et un site multilingue s'affiche en anglais :
/// les recettes ne seraient pas reproductibles. `SPECTRA_LANG=off` pour ne rien forcer.
async fn apply_language(page: &Page) {
    use chromiumoxide::cdp::browser_protocol::emulation::SetLocaleOverrideParams;
    let lang = std::env::var("SPECTRA_LANG").unwrap_or_else(|_| "fr-FR".to_string());
    if lang.trim().is_empty() || lang == "off" {
        return;
    }
    let _ = page.execute(SetLocaleOverrideParams { locale: Some(lang.clone()) }).await;
    // Plus de Emulation.setUserAgentOverride ici (2026-11-13) : posé sans userAgentMetadata,
    // il vidait navigator.userAgentData.brands, signature de robot qui a fait refuser la
    // connexion Epic Games par hCaptcha. Les langues annoncées viennent de `--accept-lang`
    // au lancement de Chrome (launcher.rs).
}

async fn install_helper(page: &Page) {
    use chromiumoxide::cdp::browser_protocol::page::AddScriptToEvaluateOnNewDocumentParams;
    apply_language(page).await;
    let src = HELPER_JS.replace("__BG_FPS__", &background_fps().to_string());
    let _ = page.execute(AddScriptToEvaluateOnNewDocumentParams::new(src.clone())).await;
    let _ = page.evaluate(src).await;
}

/// Range la fenêtre d'un onglet de travail hors de l'écran, à taille normale : elle reste
/// « visible » pour Chrome (donc elle rend et répond) sans gêner l'utilisateur.
async fn park_window(page: &Page) {
    use chromiumoxide::cdp::browser_protocol::browser::{Bounds, GetWindowForTargetParams, SetWindowBoundsParams, WindowState};
    if std::env::var("SPECTRA_PARK").as_deref() == Ok("0") {
        return;
    }
    if let Ok(w) = page.execute(GetWindowForTargetParams::default()).await {
        let id = w.result.window_id.clone();
        let normal = Bounds { window_state: Some(WindowState::Normal), ..Default::default() };
        let _ = page.execute(SetWindowBoundsParams::new(id.clone(), normal)).await;
        let b = Bounds { left: Some(-2200), top: Some(40), width: Some(1280), height: Some(800), ..Default::default() };
        let _ = page.execute(SetWindowBoundsParams::new(id, b)).await;
    }
}

/// Un onglet vu par `browser_tabs` / `browser_context`.
pub struct TabInfo {
    pub id: String,
    pub title: String,
    pub url: String,
    pub visible: bool,
    pub focused: bool,
    pub active: bool,
    /// Onglet en veille (non évalué : une page gelée ne répond plus au script).
    pub frozen: bool,
}

/// 1 = visible, 2 = a le focus.
async fn visibility(page: &Page) -> u8 {
    // Délai court : un onglet bloqué ne doit jamais bloquer toute la session.
    let r = tokio::time::timeout(std::time::Duration::from_millis(900), page.evaluate("(document.visibilityState==='visible'?1:0)+(document.hasFocus()?2:0)")).await;
    match r {
        Ok(Ok(v)) => v.into_value::<i64>().unwrap_or(0) as u8,
        _ => 0,
    }
}

impl BrowserSession {
    pub async fn launch(
        project_key: impl Into<String>,
        mode: LaunchMode,
        headless: bool,
    ) -> Result<Arc<Self>> {
        Self::launch_ex(project_key, mode, headless, false).await
    }

    /// `minimized` : fenêtre réduite (pré-chauffage), remise au premier plan à
    /// la première vraie utilisation (`foreground_once`).
    pub async fn launch_ex(
        project_key: impl Into<String>,
        mode: LaunchMode,
        headless: bool,
        minimized: bool,
    ) -> Result<Arc<Self>> {
        let project_key = project_key.into();
        let outcome: LaunchOutcome =
            launch_or_attach_ex(&project_key, mode, headless, None, minimized).await?;
        let frame_guard = crate::frame_guard::install(&outcome.ws_url).await?;

        // Enregistre cette session comme active sur ce profil AVANT de
        // retourner — que ce process ait spawn Chrome ou qu'il vienne de s'y
        // attacher, il compte désormais pour le refcount de nettoyage.
        launcher::register_active_session(&outcome.profile_dir)?;

        Ok(Arc::new(Self {
            project_key,
            port: outcome.port,
            profile_dir: outcome.profile_dir,
            owns_process: !outcome.attached_existing,
            ws_url: outcome.ws_url,
            _frame_guard: frame_guard,
            driver: Mutex::new(outcome.browser),
            pages: Mutex::new(HashMap::new()),
            active_page_id: Mutex::new(None),
            headless: outcome.headless,
            // même un Chrome déjà ouvert est remis en plein écran au premier usage
            foregrounded: std::sync::atomic::AtomicBool::new(false),
            last_activity: Arc::new(AtomicU64::new(0)),
            last_sync: AtomicU64::new(0),
            contexts: Mutex::new(HashMap::new()),
            owner_cache: std::sync::Mutex::new(HashMap::new()),
            last_use: std::sync::Mutex::new(HashMap::new()),
            frozen: std::sync::Mutex::new(std::collections::HashSet::new()),
            agents: Mutex::new(HashMap::new()),
            opened: std::sync::Mutex::new(std::collections::HashSet::new()),
            announced: std::sync::Mutex::new(std::collections::HashSet::new()),
        }))
    }

    /// Chrome répond-il encore ? Une session dont le navigateur a été fermé (onglets tous fermés,
    /// crash, fermeture par l'utilisateur) reste en mémoire : sans ce contrôle, chaque outil échoue
    /// avec « receiver is gone » jusqu'au redémarrage du serveur.
    pub async fn is_alive(&self) -> bool {
        let driver = self.driver.lock().await;
        matches!(tokio::time::timeout(std::time::Duration::from_millis(2500), driver.version()).await, Ok(Ok(_)))
    }

    /// Termine cette session. Si personne d'autre n'utilise ce Chrome, il est fermé par le protocole
    /// (`Browser.close`) : il écrit alors cookies et stockage sur disque. Un signal ne le garantit pas : une
    /// connexion ouverte juste avant l'arrêt était perdue dans 15 essais sur 24 (Chromium de Debian, conteneur).
    /// Le `Drop` reste le filet : arrêt forcé si Chrome n'a pas obéi, ou si une opération est encore en cours.
    pub async fn close(self: Arc<Self>) {
        if Arc::strong_count(&self) > 1 || launcher::shared_with_others(&self.profile_dir) {
            return;
        }
        let asked = tokio::time::timeout(std::time::Duration::from_secs(1), async { self.driver.lock().await.close().await }).await;
        if matches!(asked, Ok(Ok(_))) {
            launcher::wait_chrome_exit(&self.profile_dir, std::time::Duration::from_secs(2)).await;
        }
    }

    pub fn is_headless(&self) -> bool {
        self.headless
    }

    fn touch(&self, id: &str) {
        if let Ok(mut m) = self.last_use.lock() {
            m.insert(id.to_string(), now_ms());
        }
    }

    fn is_frozen(&self, id: &str) -> bool {
        self.frozen.lock().map(|f| f.contains(id)).unwrap_or(false)
    }

    /// Réveille un onglet en veille (sans effet sinon).
    async fn unfreeze(&self, id: &str, page: &Page) {
        let was = self.frozen.lock().map(|mut f| f.remove(id)).unwrap_or(false);
        if was {
            use chromiumoxide::cdp::browser_protocol::page::{SetWebLifecycleStateParams, SetWebLifecycleStateState};
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), page.execute(SetWebLifecycleStateParams::new(SetWebLifecycleStateState::Active))).await;
        }
    }

    /// Met en veille les onglets inactifs depuis un moment (jamais l'onglet actif). Appelé par la
    /// tâche de fond de `start_reaper`. Retourne le nombre d'onglets mis en veille.
    pub async fn freeze_idle(&self) -> usize {
        let after = freeze_after_ms();
        if after == 0 {
            return 0;
        }
        use chromiumoxide::cdp::browser_protocol::page::{SetWebLifecycleStateParams, SetWebLifecycleStateState};
        let now = now_ms();
        // jamais l'onglet actif de personne : celui de la session principale ni ceux des agents
        let mut active: std::collections::HashSet<String> = self.active_page_id.lock().await.iter().cloned().collect();
        for slot in self.agents.lock().await.values() {
            active.extend(slot.active.iter().cloned());
        }
        let candidates: Vec<(String, Page)> = {
            let pages = self.pages.lock().await;
            let last = self.last_use.lock().map(|m| m.clone()).unwrap_or_default();
            pages
                .iter()
                .filter(|(id, _)| !active.contains(id.as_str()) && !self.is_frozen(id))
                .filter(|(id, _)| now.saturating_sub(last.get(*id).copied().unwrap_or(0)) >= after)
                .map(|(id, p)| (id.clone(), p.clone()))
                .collect()
        };
        let mut n = 0;
        for (id, page) in candidates {
            let ok = tokio::time::timeout(std::time::Duration::from_secs(3), page.execute(SetWebLifecycleStateParams::new(SetWebLifecycleStateState::Frozen))).await;
            if matches!(ok, Ok(Ok(_))) {
                if let Ok(mut f) = self.frozen.lock() {
                    f.insert(id);
                }
                n += 1;
            }
        }
        n
    }

    /// Lance la tâche de fond qui met en veille les onglets inactifs. Tient la session par un
    /// pointeur faible : elle s'arrête d'elle-même quand la session disparaît.
    pub fn start_reaper(self: &Arc<Self>) {
        if freeze_after_ms() == 0 {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                let Some(s) = weak.upgrade() else { return };
                s.freeze_idle().await;
            }
        });
    }

    /// Onglets dans le périmètre de `agent` : les siens, ou (session principale, `None`) ceux qu'aucun agent ne possède.
    async fn scope_ids(&self, agent: Option<&str>) -> Vec<String> {
        let slots = self.agents.lock().await;
        let all: Vec<String> = self.pages.lock().await.keys().cloned().collect();
        match agent {
            Some(a) => slots.get(a).map(|s| s.pages.iter().cloned().collect()).unwrap_or_default(),
            None => all.into_iter().filter(|id| !slots.values().any(|s| s.pages.contains(id))).collect(),
        }
    }

    /// Propriétaire (agent) d'un onglet, `None` = session principale.
    pub async fn owner_of(&self, id: &str) -> Option<String> {
        self.agents.lock().await.iter().find(|(_, s)| s.pages.contains(id)).map(|(k, _)| k.clone())
    }

    /// Onglet actif du périmètre.
    async fn active_of(&self, agent: Option<&str>) -> Option<String> {
        match agent {
            Some(a) => self.agents.lock().await.get(a).and_then(|s| s.active.clone()),
            None => self.active_page_id.lock().await.clone(),
        }
    }

    async fn set_active_of(&self, agent: Option<&str>, id: Option<String>) {
        match agent {
            Some(a) => {
                if let Some(s) = self.agents.lock().await.get_mut(a) {
                    s.active = id;
                }
            }
            None => *self.active_page_id.lock().await = id,
        }
    }

    fn mark_opened(&self, id: &str) {
        if let Ok(mut o) = self.opened.lock() {
            o.insert(id.to_string());
        }
    }

    fn was_opened_by_us(&self, id: &str) -> bool {
        self.opened.lock().map(|o| o.contains(id)).unwrap_or(false)
    }

    /// Ferme les onglets que SPECTRA a ouverts dans ce périmètre, sauf l'actif. Jamais ceux de l'utilisateur,
    /// jamais ceux d'un autre agent. Retourne le nombre fermé.
    pub async fn clean_tabs(&self) -> usize {
        self.clean_tabs_for(None).await
    }

    pub async fn clean_tabs_for(&self, agent: Option<&str>) -> usize {
        let active = self.active_of(agent).await;
        let ids: Vec<String> = self.scope_ids(agent).await.into_iter().filter(|k| Some(k.as_str()) != active.as_deref() && self.was_opened_by_us(k)).collect();
        let mut n = 0;
        for id in ids {
            if self.close_page(&id).await.is_ok() {
                n += 1;
            }
        }
        n
    }

    /// Respecte le plafond d'onglets du périmètre : ferme les plus anciens inactifs OUVERTS PAR SPECTRA
    /// (jamais l'actif, ni `keep`, ni un onglet de l'utilisateur).
    async fn enforce_tab_cap(&self, keep: &str, agent: Option<&str>) {
        let cap = max_tabs();
        let active = self.active_of(agent).await;
        let scope = self.scope_ids(agent).await;
        let last = self.last_use.lock().map(|m| m.clone()).unwrap_or_default();
        let total = scope.len();
        if total <= cap {
            return;
        }
        let mut ids: Vec<(u64, String)> = scope
            .into_iter()
            .filter(|k| k.as_str() != keep && Some(k.as_str()) != active.as_deref() && self.was_opened_by_us(k))
            .map(|k| (last.get(&k).copied().unwrap_or(0), k))
            .collect();
        ids.sort();
        for (_, id) in ids.into_iter().take(total - cap) {
            let _ = self.close_page(&id).await;
        }
    }

    /// Maximise la fenêtre et la met au premier plan, une seule fois, au premier
    /// usage réel. Sans effet en headless, si SPECTRA_FOCUS=0, ou si Chrome
    /// était déjà ouvert avant nous.
    pub async fn foreground_once(&self) {
        if self.foregrounded.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let driver = self.driver.lock().await;
        launcher::foreground_window(&driver, self.headless).await;
    }

    pub fn was_attached_not_spawned(&self) -> bool {
        !self.owns_process
    }

    /// URL websocket CDP de cette session, utilisée par recipe-runner.mjs
    /// pour ouvrir sa propre connexion CDP côté Node (voir spectra-tools::recipe).
    pub fn ws_url(&self) -> &str {
        &self.ws_url
    }

    /// Retourne l'id de la page active de la SESSION PRINCIPALE (celle qui n'a pas d'`agent_id`), en
    /// créant/adoptant le premier onglet si besoin. Les onglets des agents n'en font jamais partie.
    ///
    /// Quand ce process vient de spawn Chrome (`owns_process`), l'onglet natif
    /// "New Tab" que Chrome ouvre toujours lui-même au démarrage n'est pas
    /// forcément déjà visible via `driver.pages()` au moment du tout premier
    /// appel : son évènement CDP `Target.targetCreated` est traité de façon
    /// asynchrone par le handler. Sans ce retry, on concluait à tort qu'aucune
    /// page n'existait et on en spawnait une seconde (`new_page`).
    pub async fn ensure_active_page(&self) -> Result<String> {
        {
            let active = self.active_page_id.lock().await;
            if let Some(id) = active.as_ref() {
                return Ok(id.clone());
            }
        }

        let driver = self.driver.lock().await;
        let mut existing_pages = driver.pages().await?;
        if existing_pages.is_empty() && self.owns_process {
            for _ in 0..10 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                existing_pages = driver.pages().await?;
                if !existing_pages.is_empty() {
                    break;
                }
            }
        }
        let agent_pages: std::collections::HashSet<String> = self.agents.lock().await.values().flat_map(|s| s.pages.iter().cloned()).collect();
        let free = existing_pages
            .into_iter()
            .find(|p| self.foreign_owner_of(p).is_none() && !agent_pages.contains(&format!("p{}", p.target_id().inner())));
        let (page, created) = if let Some(p) = free {
            (p, false)
        } else {
            // tous les onglets existants sont à d'autres agents : on ouvre le nôtre
            (driver.new_page("about:blank").await?, true)
        };
        drop(driver);
        let target = page.target_id().inner().to_string();
        launcher::claim_tab(&self.profile_dir, &target);
        if created {
            launcher::mark_created(&self.profile_dir, &target);
        }

        crate::observers::ensure_observing(&page, &self.project_key).await.ok();
        install_helper(&page).await;

        let id = format!("p{}", page.target_id().inner());
        if created {
            self.mark_opened(&id);
        }
        let mut pages = self.pages.lock().await;
        pages.insert(id.clone(), page);
        drop(pages);

        *self.active_page_id.lock().await = Some(id.clone());
        Ok(id)
    }

    /// PID de l'autre agent qui loue cet onglet, s'il y en a un (vivant).
    fn foreign_owner_of(&self, page: &Page) -> Option<u32> {
        let target = page.target_id().inner().to_string();
        let mut cache = self.owner_cache.lock().ok()?;
        launcher::foreign_owner(&self.profile_dir, &target, &mut cache)
    }

    pub async fn page_ids(&self) -> Vec<String> {
        self.pages.lock().await.keys().cloned().collect()
    }

    /// Ouvre un nouvel onglet de la session principale et le rend actif.
    pub async fn new_page(&self, url: &str) -> Result<String> {
        self.new_page_ex(url, false, false).await
    }

    /// Onglet actif de la session principale.
    pub async fn active_page(&self) -> Option<String> {
        self.active_page_id.lock().await.clone()
    }

    /// Ouvre un onglet de la session principale. `isolated` : dans un contexte de navigation séparé
    /// (cookies, stockage et sessions distincts : simuler un second utilisateur) tout en restant dans le
    /// MÊME Chrome. L'onglet est loué à ce process. `background` : ne vole ni le focus ni l'onglet affiché
    /// (recettes en parallèle).
    pub async fn new_page_ex(&self, url: &str, isolated: bool, background: bool) -> Result<String> {
        self.new_page_in(None, url, isolated, background, !background).await
    }

    // ───────────────────────── sessions d'agent ─────────────────────────

    /// Crée (ou retrouve) l'espace d'un agent. `isolated` : un contexte de navigation à lui, partagé par
    /// tous SES onglets et par aucun autre (cookies et stockage séparés). Sans effet si déjà créé.
    pub async fn begin_agent(&self, agent: &str, isolated: bool) -> Result<()> {
        {
            let slots = self.agents.lock().await;
            if let Some(s) = slots.get(agent) {
                if s.ctx.is_some() || !isolated {
                    return Ok(());
                }
            }
        }
        let ctx = if isolated {
            use chromiumoxide::cdp::browser_protocol::target::CreateBrowserContextParams;
            let driver = self.driver.lock().await;
            Some(driver.create_browser_context(CreateBrowserContextParams::default()).await?)
        } else {
            None
        };
        let mut slots = self.agents.lock().await;
        let now = now_ms();
        let slot = slots.entry(agent.to_string()).or_insert_with(|| AgentSlot { created_ms: now, last_activity_ms: now, ..Default::default() });
        if slot.ctx.is_none() {
            slot.ctx = ctx;
        }
        Ok(())
    }

    async fn touch_agent(&self, agent: &str) {
        if let Some(s) = self.agents.lock().await.get_mut(agent) {
            s.last_activity_ms = now_ms();
        }
    }

    pub async fn has_agent(&self, agent: &str) -> bool {
        self.agents.lock().await.contains_key(agent)
    }

    /// Sessions d'agent de ce Chrome (diagnostic).
    pub async fn agent_summaries(&self) -> Vec<AgentSummary> {
        let now = now_ms();
        let mut v: Vec<AgentSummary> = self
            .agents
            .lock()
            .await
            .iter()
            .map(|(k, s)| AgentSummary { session: k.clone(), tabs: s.pages.len(), isolated: s.ctx.is_some(), idle_s: now.saturating_sub(s.last_activity_ms) / 1000 })
            .collect();
        v.sort_by(|a, b| a.session.cmp(&b.session));
        v
    }

    /// Agents inactifs depuis au moins `idle_ms` millisecondes.
    pub async fn idle_agents(&self, idle_ms: u64) -> Vec<String> {
        let now = now_ms();
        self.agents.lock().await.iter().filter(|(_, s)| now.saturating_sub(s.last_activity_ms) >= idle_ms).map(|(k, _)| k.clone()).collect()
    }

    /// Ferme la session d'un agent : ses onglets, son contexte isolé, ses journaux. Les onglets de
    /// l'utilisateur et des autres agents ne sont jamais touchés. Retourne le nombre d'onglets fermés.
    pub async fn end_agent(&self, agent: &str) -> Result<usize> {
        let ids: Vec<String> = {
            let slots = self.agents.lock().await;
            let Some(s) = slots.get(agent) else { anyhow::bail!("session inconnue: {agent}") };
            s.pages.iter().cloned().collect()
        };
        let mut n = 0;
        for id in ids {
            if self.close_page(&id).await.is_ok() {
                n += 1;
            }
        }
        let slot = self.agents.lock().await.remove(agent);
        if let Some(ctx) = slot.and_then(|s| s.ctx) {
            let driver = self.driver.lock().await;
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), driver.dispose_browser_context(ctx)).await;
        }
        Ok(n)
    }

    /// Ferme les onglets que Spectra avait ouverts pour un process aujourd'hui disparu (agent planté ou
    /// tué). Les onglets de l'utilisateur n'ont jamais été « ouverts par Spectra » : ils sont épargnés.
    pub async fn sweep_orphans(&self) -> usize {
        let dead = {
            let Ok(mut cache) = self.owner_cache.lock() else { return 0 };
            launcher::dead_created_tabs(&self.profile_dir, &mut cache)
        };
        if dead.is_empty() {
            return 0;
        }
        let pages: Vec<Page> = {
            let d = self.driver.lock().await;
            d.pages().await.unwrap_or_default()
        };
        let mut n = 0;
        for p in pages {
            let target = p.target_id().inner().to_string();
            if dead.contains(&target) {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(5), p.close()).await;
                release_page_state(&target).await;
                n += 1;
            }
        }
        launcher::drop_tab_entries(&self.profile_dir, &dead);
        n
    }

    /// Ouvre un onglet dans le périmètre de `agent` (`None` = session principale).
    /// `make_active` : devient l'onglet actif de ce périmètre.
    pub async fn new_page_in(&self, agent: Option<&str>, url: &str, isolated: bool, background: bool, make_active: bool) -> Result<String> {
        let agent_ctx = match agent {
            Some(a) => {
                self.begin_agent(a, false).await?;
                self.agents.lock().await.get(a).and_then(|s| s.ctx.clone())
            }
            None => None,
        };
        let mut ctx_id = None;
        let page = {
            let driver = self.driver.lock().await;
            use chromiumoxide::cdp::browser_protocol::target::{CreateBrowserContextParams, CreateTargetParams};
            let mut params = CreateTargetParams::new(url);
            if let Some(c) = agent_ctx {
                params.browser_context_id = Some(c);
                params.new_window = Some(true);
            } else if isolated {
                let ctx = driver.create_browser_context(CreateBrowserContextParams::default()).await?;
                params.browser_context_id = Some(ctx.clone());
                params.new_window = Some(true);
                ctx_id = Some(ctx);
            } else if background || agent.is_some() {
                params.new_window = Some(true);
            }
            driver.new_page(params).await?
        };

        let target = page.target_id().inner().to_string();
        // loué et marqué « ouvert par Spectra » AVANT tout le reste : un autre process ne peut pas l'adopter
        launcher::claim_tab(&self.profile_dir, &target);
        launcher::mark_created(&self.profile_dir, &target);
        crate::observers::ensure_observing(&page, &self.project_key).await.ok();
        install_helper(&page).await;
        if background || agent.is_some() {
            park_window(&page).await;
        }

        let id = format!("p{}", page.target_id().inner());
        if let Some(c) = ctx_id {
            self.contexts.lock().await.insert(id.clone(), c);
        }
        self.mark_opened(&id);
        let mut pages = self.pages.lock().await;
        pages.insert(id.clone(), page);
        drop(pages);
        self.touch(&id);

        if let Some(a) = agent {
            if let Some(s) = self.agents.lock().await.get_mut(a) {
                s.pages.insert(id.clone());
                s.last_activity_ms = now_ms();
                if make_active || s.active.is_none() {
                    s.active = Some(id.clone());
                }
            }
        } else if make_active {
            *self.active_page_id.lock().await = Some(id.clone());
        }
        self.enforce_tab_cap(&id, agent).await;
        Ok(id)
    }

    /// Onglets que la page `opener` vient d'ouvrir (lien `target=_blank`, `window.open`), annoncés une fois :
    /// `(id, adresse)`. Ils rejoignent le périmètre de l'agent dont la page les a ouverts ; sans cela, ils
    /// tombaient dans la session principale, hors de sa portée. Le lien d'ouverture vient de Chrome : un
    /// onglet ouvert au même moment par l'utilisateur n'est jamais pris.
    pub async fn take_popups(&self, agent: Option<&str>, opener: &str) -> Vec<(String, String)> {
        let pages: Vec<Page> = {
            let d = self.driver.lock().await;
            d.pages().await.unwrap_or_default()
        };
        let fresh: Vec<Page> = pages
            .into_iter()
            .filter(|p| p.opener_id().as_ref().is_some_and(|o| o.inner() == opener))
            .filter(|p| self.announced.lock().map(|mut a| a.insert(p.target_id().inner().to_string())).unwrap_or(false))
            .collect();
        if fresh.is_empty() {
            return Vec::new();
        }
        for p in &fresh {
            launcher::claim_tab(&self.profile_dir, p.target_id().inner());
        }
        self.sync_pages().await;
        // La session principale suit l'onglet affiché (`follow_user_tab`) : sans remettre la page de l'agent
        // devant, l'action suivante viserait en silence l'onglet qui vient de s'ouvrir.
        if agent.is_none() {
            let page = self.pages.lock().await.get(&format!("p{opener}")).cloned();
            if let Some(p) = page {
                p.bring_to_front().await.ok();
            }
        }
        let mut out = Vec::new();
        for p in fresh {
            let id = format!("p{}", p.target_id().inner());
            if let Some(a) = agent {
                if let Some(s) = self.agents.lock().await.get_mut(a) {
                    s.pages.insert(id.clone());
                }
            }
            self.touch(&id);
            out.push((id, p.url().await.ok().flatten().unwrap_or_default()));
        }
        out
    }

    /// Ferme un onglet précis. Si c'était l'onglet actif de son périmètre, le prochain appel en
    /// adoptera un autre (ou en créera un).
    pub async fn close_page(&self, page_id: &str) -> Result<()> {
        let page = {
            let mut pages = self.pages.lock().await;
            pages.remove(page_id).with_context(|| format!("page inconnue: {page_id}"))?
        };
        let target = page.target_id().inner().to_string();
        if let Ok(mut f) = self.frozen.lock() {
            f.remove(page_id);
        }
        if let Ok(mut m) = self.last_use.lock() {
            m.remove(page_id);
        }
        // Un onglet gelé ne répond plus à Page.close : on le réveille d'abord.
        {
            use chromiumoxide::cdp::browser_protocol::page::{SetWebLifecycleStateParams, SetWebLifecycleStateState};
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), page.execute(SetWebLifecycleStateParams::new(SetWebLifecycleStateState::Active))).await;
        }
        let id = page.target_id().clone();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), page.close()).await;
        // Chrome répond avant d'avoir retiré l'onglet : la liste qui suit le montrerait encore.
        for _ in 0..25 {
            if self.driver.lock().await.get_page(id.clone()).await.is_err() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        launcher::release_tabs(&self.profile_dir, Some(&target));
        launcher::drop_tab_entries(&self.profile_dir, std::slice::from_ref(&target));
        release_page_state(&target).await;
        if let Ok(mut o) = self.opened.lock() {
            o.remove(page_id);
        }
        if let Some(ctx) = self.contexts.lock().await.remove(page_id) {
            let driver = self.driver.lock().await;
            let _ = driver.dispose_browser_context(ctx).await;
        }

        for slot in self.agents.lock().await.values_mut() {
            if slot.pages.remove(page_id) && slot.active.as_deref() == Some(page_id) {
                slot.active = slot.pages.iter().next().cloned();
            }
        }
        let mut active = self.active_page_id.lock().await;
        if active.as_deref() == Some(page_id) {
            *active = None;
        }
        Ok(())
    }

    /// Sélectionne un onglet de la session principale comme onglet actif.
    pub async fn select_page(&self, page_id: &str) -> Result<()> {
        self.select_page_for(None, page_id).await
    }

    /// Sélectionne un onglet DU PÉRIMÈTRE (celui de l'agent, ou de la session principale) comme actif.
    pub async fn select_page_for(&self, agent: Option<&str>, page_id: &str) -> Result<()> {
        if !self.scope_ids(agent).await.iter().any(|i| i == page_id) {
            anyhow::bail!("page inconnue dans cette session: {page_id}");
        }
        let pages = self.pages.lock().await;
        let Some(page) = pages.get(page_id).cloned() else {
            anyhow::bail!("page inconnue: {page_id}");
        };
        drop(pages);
        self.unfreeze(page_id, &page).await;
        self.touch(page_id);
        page.bring_to_front().await.ok();
        self.set_active_of(agent, Some(page_id.to_string())).await;
        Ok(())
    }

    /// Retire de nos tables des onglets qui n'existent plus dans Chrome (fermés par l'utilisateur, popups
    /// refermées) et libère tout ce que Spectra gardait pour eux.
    async fn drop_dead(&self, ids: Vec<String>) {
        for id in ids {
            if let Ok(mut f) = self.frozen.lock() {
                f.remove(&id);
            }
            if let Ok(mut m) = self.last_use.lock() {
                m.remove(&id);
            }
            if let Ok(mut o) = self.opened.lock() {
                o.remove(&id);
            }
            if let Some(t) = id.strip_prefix('p') {
                if let Ok(mut a) = self.announced.lock() {
                    a.remove(t);
                }
                release_page_state(t).await;
                launcher::drop_tab_entries(&self.profile_dir, &[t.to_string()]);
            }
            if let Some(ctx) = self.contexts.lock().await.remove(&id) {
                let driver = self.driver.lock().await;
                let _ = driver.dispose_browser_context(ctx).await;
            }
            for slot in self.agents.lock().await.values_mut() {
                if slot.pages.remove(&id) && slot.active.as_deref() == Some(id.as_str()) {
                    slot.active = slot.pages.iter().next().cloned();
                }
            }
        }
    }

    /// Aligne la table des onglets sur Chrome (onglets ouverts par l'utilisateur,
    /// popups, onglets fermés) et pose le script d'aide sur les nouveaux.
    pub async fn sync_pages(&self) {
        let pages: Vec<Page> = {
            let d = self.driver.lock().await;
            d.pages().await.unwrap_or_default()
        };
        if pages.is_empty() {
            return; // échec transitoire : ne rien effacer
        }
        let live: std::collections::HashSet<String> =
            pages.iter().map(|p| format!("p{}", p.target_id().inner())).collect();
        // un onglet désormais loué par un autre agent sort de notre table
        let stolen: Vec<String> = pages.iter().filter(|p| self.foreign_owner_of(p).is_some()).map(|p| format!("p{}", p.target_id().inner())).collect();
        let mut fresh = Vec::new();
        let mut gone: Vec<String> = Vec::new();
        {
            let mut map = self.pages.lock().await;
            map.retain(|k, _| {
                let keep = live.contains(k) && !stolen.contains(k);
                if !keep {
                    gone.push(k.clone());
                }
                keep
            });
            for p in pages {
                let id = format!("p{}", p.target_id().inner());
                if !map.contains_key(&id) && self.foreign_owner_of(&p).is_none() {
                    map.insert(id, p.clone());
                    fresh.push(p);
                }
            }
        }
        self.drop_dead(gone.into_iter().filter(|id| !live.contains(id)).collect()).await;
        for p in fresh {
            crate::observers::ensure_observing(&p, &self.project_key).await.ok();
            install_helper(&p).await;
        }
        let mut active = self.active_page_id.lock().await;
        if let Some(a) = active.as_ref() {
            if !live.contains(a) {
                *active = None;
            }
        }
    }

    /// Mode copilote : si l'utilisateur a changé d'onglet (un autre onglet est
    /// visible/au focus alors que l'actif ne l'est pas), on le suit. Réservé à la session
    /// principale et à SES onglets : on ne « suit » jamais l'utilisateur sur l'onglet d'un agent.
    async fn follow_user_tab(&self) {
        let scope: std::collections::HashSet<String> = self.scope_ids(None).await.into_iter().collect();
        let map: HashMap<String, Page> = self.pages.lock().await.iter().filter(|(k, _)| scope.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        if map.len() < 2 {
            return;
        }
        let active = self.active_page_id.lock().await.clone();
        let mut best: Option<(u8, String)> = None;
        let mut active_score = 0u8;
        for (id, p) in &map {
            if self.is_frozen(id) {
                continue;
            }
            let sc = visibility(p).await;
            if Some(id) == active.as_ref() {
                active_score = sc;
            }
            if sc > 0 && best.as_ref().map_or(true, |b| sc > b.0) {
                best = Some((sc, id.clone()));
            }
        }
        if let Some((sc, id)) = best {
            if active.as_deref() != Some(id.as_str()) && sc > active_score {
                *self.active_page_id.lock().await = Some(id);
            }
        }
    }

    /// Au plus toutes les 1,5 s : resynchronise les onglets et suit l'utilisateur.
    async fn maybe_sync(&self) {
        let now = now_ms();
        if now.saturating_sub(self.last_sync.load(Ordering::SeqCst)) < 1500 {
            return;
        }
        self.last_sync.store(now, Ordering::SeqCst);
        self.sync_pages().await;
        self.follow_user_tab().await;
    }

    /// Onglets de la session principale.
    pub async fn describe_pages(&self) -> Vec<TabInfo> {
        self.describe_pages_for(None).await
    }

    /// Onglets du périmètre de `agent` (jamais ceux d'un autre).
    pub async fn describe_pages_for(&self, agent: Option<&str>) -> Vec<TabInfo> {
        self.sync_pages().await;
        let scope: std::collections::HashSet<String> = self.scope_ids(agent).await.into_iter().collect();
        let map: HashMap<String, Page> = self.pages.lock().await.iter().filter(|(k, _)| scope.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let active = self.active_of(agent).await;
        let mut out = Vec::new();
        for (id, p) in map {
            let url = p.url().await.ok().flatten().unwrap_or_default();
            if self.is_frozen(&id) {
                // Une page en veille n'exécute plus de script : on ne l'interroge pas (elle resterait muette).
                out.push(TabInfo { active: active.as_deref() == Some(id.as_str()), id, title: String::new(), url, visible: false, focused: false, frozen: true });
                continue;
            }
            let title = tokio::time::timeout(std::time::Duration::from_millis(900), p.get_title()).await.ok().and_then(|r| r.ok()).flatten().unwrap_or_default();
            let vis = visibility(&p).await;
            out.push(TabInfo { active: active.as_deref() == Some(id.as_str()), id, title, url, visible: vis & 1 == 1, focused: vis & 2 == 2, frozen: false });
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Dit à la page que l'agent agit : le régulateur la laisse à plein régime
    /// jusqu'à 2,5 s après la dernière action.
    async fn mark_active(&self, page: &Page) {
        let now = now_ms();
        self.last_activity.store(now, Ordering::SeqCst);
        let _ = page.evaluate("window.__sp&&(window.__sp.active=true)").await;
        let page = page.clone();
        let la = self.last_activity.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
            if now_ms().saturating_sub(la.load(Ordering::SeqCst)) >= 2400 {
                let _ = page.evaluate("window.__sp&&(window.__sp.active=false)").await;
            }
        });
    }

    /// Onglet visé par un appel d'agent : `page_id` doit être À LUI ; sans `page_id`, son onglet attitré
    /// (créé au premier besoin). Jamais « le dernier onglet sélectionné » d'un autre.
    async fn resolve_agent_page(&self, agent: &str, page_id: Option<&str>) -> Result<String> {
        self.begin_agent(agent, false).await?;
        if let Some(id) = page_id {
            let owner = self.owner_of(id).await;
            if owner.as_deref() != Some(agent) {
                anyhow::bail!(
                    "l'onglet {id} n'appartient pas à la session « {agent} » ({}). Ouvre le tien avec browser_tabs action=new",
                    owner.map(|o| format!("il est à « {o} »")).unwrap_or_else(|| "il est à la session principale".to_string())
                );
            }
            return Ok(id.to_string());
        }
        if let Some(id) = self.active_of(Some(agent)).await {
            if self.pages.lock().await.contains_key(&id) {
                return Ok(id);
            }
        }
        let existing = self.agents.lock().await.get(agent).and_then(|s| s.pages.iter().next().cloned());
        if let Some(id) = existing {
            self.set_active_of(Some(agent), Some(id.clone())).await;
            return Ok(id);
        }
        self.new_page_in(Some(agent), "about:blank", false, true, true).await
    }

    /// Id de l'onglet visé : celui de l'agent, ou de la session principale (jamais celui d'un autre).
    async fn resolve_page_id(&self, agent: Option<&str>, page_id: Option<&str>) -> Result<String> {
        Ok(match agent {
            Some(a) => self.resolve_agent_page(a, page_id).await?,
            None => match page_id {
                Some(id) => {
                    if let Some(o) = self.owner_of(id).await {
                        anyhow::bail!("l'onglet {id} appartient à la session « {o} » : seule cette session peut l'utiliser");
                    }
                    id.to_string()
                }
                None => {
                    self.ensure_active_page().await?;
                    self.maybe_sync().await;
                    // l'onglet actif a pu changer (suivi de l'utilisateur) ou disparaître
                    self.ensure_active_page().await?
                }
            },
        })
    }

    /// L'onglet visé, SANS la garde des dialogues (pour répondre justement à un dialogue en attente).
    pub async fn page_in(&self, agent: Option<&str>, page_id: Option<&str>) -> Result<Page> {
        let id = self.resolve_page_id(agent, page_id).await?;
        let pages = self.pages.lock().await;
        pages.get(&id).cloned().with_context(|| format!("page inconnue: {id}"))
    }

    /// Exécute `f` sur un onglet de la session principale (voir `with_page_as`).
    pub async fn with_page<F, Fut, T>(&self, page_id: Option<&str>, f: F) -> Result<T>
    where
        F: FnOnce(Page) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        self.with_page_as(None, page_id, f).await
    }

    /// Exécute `f` sur un onglet du périmètre de `agent` (`None` = session principale).
    ///
    /// - Un agent n'atteint que SES onglets ; la session principale n'atteint jamais ceux d'un agent.
    /// - Si une question JavaScript (confirm/prompt/beforeunload) est ou devient en attente sur la page,
    ///   l'appel s'arrête aussitôt avec une erreur qui la décrit (voir dialogs.rs) : la page est bloquée par
    ///   Chrome tant que l'agent n'a pas décidé avec `browser_dialog`.
    pub async fn with_page_as<F, Fut, T>(&self, agent: Option<&str>, page_id: Option<&str>, f: F) -> Result<T>
    where
        F: FnOnce(Page) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let id = self.resolve_page_id(agent, page_id).await?;
        let page = {
            let pages = self.pages.lock().await;
            pages.get(&id).cloned().with_context(|| format!("page inconnue: {id}"))?
        };
        if let Some(pid) = self.foreign_owner_of(&page) {
            anyhow::bail!(
                "l'onglet {id} est utilisé par un autre agent (pid {pid}) : ouvre le tien avec browser_tabs action=new (isolated=true pour des cookies séparés)"
            );
        }
        let target = page.target_id().inner().to_string();
        launcher::claim_tab(&self.profile_dir, &target);
        if let Some(a) = agent {
            self.touch_agent(a).await;
        }
        // Une question en attente bloque la page : AUCUNE commande ne doit lui être envoyée avant (elles
        // resteraient accrochées jusqu'au refus automatique).
        if let Some(d) = crate::dialogs::pending(&target) {
            anyhow::bail!(crate::dialogs::blocked_message(&d));
        }
        let work = async {
            self.unfreeze(&id, &page).await;
            self.touch(&id);
            self.mark_active(&page).await;
            f(page.clone()).await
        };
        tokio::select! {
            biased;
            d = crate::dialogs::wait_pending(&target) => Err(anyhow::anyhow!(crate::dialogs::blocked_message(&d))),
            r = work => r,
        }
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        // Se désenregistre du registre de sessions actives pour ce profil.
        // Seule la DERNIÈRE session à se détacher (registre vide après
        // retrait) tue réellement Chrome — voir le module doc de launcher.rs
        // sur le registre de sessions. `driver: Mutex<Browser>` n'a plus
        // aucun handle process à tuer lui-même (toujours obtenu via
        // `connect()`, jamais `launch()`) : le taskkill explicite ci-dessous,
        // basé sur le PID persisté par le spawner d'origine, est désormais
        // le SEUL mécanisme qui met fin au process Chrome.
        crate::launcher::release_tabs(&self.profile_dir, None);
        let is_last = crate::launcher::deregister_session_and_check_last(&self.profile_dir);
        if is_last {
            crate::launcher::kill_shared_chrome(&self.profile_dir);
        }
    }
}
