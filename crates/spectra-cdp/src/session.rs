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
            driver: Mutex::new(outcome.browser),
            pages: Mutex::new(HashMap::new()),
            active_page_id: Mutex::new(None),
            headless,
            // même un Chrome déjà ouvert est remis en plein écran au premier usage
            foregrounded: std::sync::atomic::AtomicBool::new(false),
            last_activity: Arc::new(AtomicU64::new(0)),
            last_sync: AtomicU64::new(0),
            contexts: Mutex::new(HashMap::new()),
            owner_cache: std::sync::Mutex::new(HashMap::new()),
            last_use: std::sync::Mutex::new(HashMap::new()),
            frozen: std::sync::Mutex::new(std::collections::HashSet::new()),
        }))
    }

    /// Chrome répond-il encore ? Une session dont le navigateur a été fermé (onglets tous fermés,
    /// crash, fermeture par l'utilisateur) reste en mémoire : sans ce contrôle, chaque outil échoue
    /// avec « receiver is gone » jusqu'au redémarrage du serveur.
    pub async fn is_alive(&self) -> bool {
        let driver = self.driver.lock().await;
        matches!(tokio::time::timeout(std::time::Duration::from_millis(2500), driver.version()).await, Ok(Ok(_)))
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
        let active = self.active_page_id.lock().await.clone();
        let candidates: Vec<(String, Page)> = {
            let pages = self.pages.lock().await;
            let last = self.last_use.lock().map(|m| m.clone()).unwrap_or_default();
            pages
                .iter()
                .filter(|(id, _)| Some(id.as_str()) != active.as_deref() && !self.is_frozen(id))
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

    /// Ferme tous les onglets de cette session sauf l'actif (et ceux des autres agents). Retourne le nombre fermé.
    pub async fn clean_tabs(&self) -> usize {
        let active = self.active_page_id.lock().await.clone();
        let ids: Vec<String> = self.pages.lock().await.keys().filter(|k| Some(k.as_str()) != active.as_deref()).cloned().collect();
        let mut n = 0;
        for id in ids {
            if self.close_page(&id).await.is_ok() {
                n += 1;
            }
        }
        n
    }

    /// Respecte le plafond d'onglets : ferme les plus anciens inactifs (jamais l'actif ni `keep`).
    async fn enforce_tab_cap(&self, keep: &str) {
        let cap = max_tabs();
        let active = self.active_page_id.lock().await.clone();
        let mut ids: Vec<(u64, String)> = {
            let pages = self.pages.lock().await;
            let last = self.last_use.lock().map(|m| m.clone()).unwrap_or_default();
            pages.keys().filter(|k| k.as_str() != keep && Some(k.as_str()) != active.as_deref()).map(|k| (last.get(k).copied().unwrap_or(0), k.clone())).collect()
        };
        let total = ids.len() + 1 + usize::from(active.as_deref().is_some_and(|a| a != keep));
        if total <= cap {
            return;
        }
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

    /// Retourne l'id de la page active, en créant/adoptant le premier onglet si besoin.
    ///
    /// Quand ce process vient de spawn Chrome (`owns_process`), l'onglet natif
    /// "New Tab" que Chrome ouvre toujours lui-même au démarrage n'est pas
    /// forcément déjà visible via `driver.pages()` au moment du tout premier
    /// appel : son évènement CDP `Target.targetCreated` est traité de façon
    /// asynchrone par le handler, et peut ne pas encore être passé juste après
    /// `Browser::launch()`. Sans ce retry, on concluait à tort qu'aucune page
    /// n'existait et on en spawnait une seconde (`new_page`) — d'où les deux
    /// onglets observés en usage réel (un "New Tab" vide + un onglet Spectra),
    /// alors qu'un seul onglet par navigateur suffit et coûte moins cher.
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
        let free = existing_pages.into_iter().find(|p| self.foreign_owner_of(p).is_none());
        let page = if let Some(p) = free {
            p
        } else {
            // tous les onglets existants sont à d'autres agents : on ouvre le nôtre
            driver.new_page("about:blank").await?
        };
        drop(driver);
        launcher::claim_tab(&self.profile_dir, &page.target_id().inner().to_string());

        crate::observers::ensure_observing(&page, &self.project_key).await.ok();
        install_helper(&page).await;

        let id = format!("p{}", page.target_id().inner());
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

    /// Ouvre un nouvel onglet et le rend actif — jusqu'ici jamais réellement
    /// implémenté malgré `browser_tabs(action="new")` documenté comme
    /// fonctionnel: le tool ignorait silencieusement `action` et retournait
    /// toujours juste la liste des pages existantes.
    pub async fn new_page(&self, url: &str) -> Result<String> {
        self.new_page_ex(url, false, false).await
    }

    pub async fn active_page(&self) -> Option<String> {
        self.active_page_id.lock().await.clone()
    }

    /// Ouvre un onglet. `isolated` : dans un contexte de navigation séparé (cookies,
    /// stockage et sessions distincts : simuler un second utilisateur) tout en restant
    /// dans le MÊME Chrome. L'onglet est loué à ce process.
    /// `background` : ne vole ni le focus ni l'onglet affiché (recettes en parallèle).
    pub async fn new_page_ex(&self, url: &str, isolated: bool, background: bool) -> Result<String> {
        let mut ctx_id = None;
        let page = {
            let driver = self.driver.lock().await;
            if isolated {
                use chromiumoxide::cdp::browser_protocol::target::{CreateBrowserContextParams, CreateTargetParams};
                let ctx = driver.create_browser_context(CreateBrowserContextParams::default()).await?;
                let mut params = CreateTargetParams::new(url);
                params.browser_context_id = Some(ctx.clone());
                params.new_window = Some(true);
                ctx_id = Some(ctx);
                driver.new_page(params).await?
            } else {
                use chromiumoxide::cdp::browser_protocol::target::CreateTargetParams;
                let mut params = CreateTargetParams::new(url);
                if background {
                    params.new_window = Some(true);
                }
                driver.new_page(params).await?
            }
        };

        crate::observers::ensure_observing(&page, &self.project_key).await.ok();
        install_helper(&page).await;
        launcher::claim_tab(&self.profile_dir, &page.target_id().inner().to_string());
        if background {
            park_window(&page).await;
        }

        let id = format!("p{}", page.target_id().inner());
        if let Some(c) = ctx_id {
            self.contexts.lock().await.insert(id.clone(), c);
        }
        let mut pages = self.pages.lock().await;
        pages.insert(id.clone(), page);
        drop(pages);
        self.touch(&id);

        // Les recettes en parallèle (background) ne prennent pas la place de l'onglet actif.
        if !background {
            *self.active_page_id.lock().await = Some(id.clone());
        }
        self.enforce_tab_cap(&id).await;
        Ok(id)
    }

    /// Ferme un onglet précis. Si c'était l'onglet actif, le prochain appel à
    /// `ensure_active_page` en adoptera un autre parmi ceux restants (ou en
    /// créera un si plus aucun n'existe).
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
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), page.close()).await;
        launcher::release_tabs(&self.profile_dir, Some(&target));
        if let Some(ctx) = self.contexts.lock().await.remove(page_id) {
            let driver = self.driver.lock().await;
            let _ = driver.dispose_browser_context(ctx).await;
        }

        let mut active = self.active_page_id.lock().await;
        if active.as_deref() == Some(page_id) {
            *active = None;
        }
        Ok(())
    }

    /// Sélectionne un onglet existant comme onglet actif (celui utilisé par
    /// défaut quand un tool omet `page_id`).
    pub async fn select_page(&self, page_id: &str) -> Result<()> {
        let pages = self.pages.lock().await;
        let Some(page) = pages.get(page_id).cloned() else {
            anyhow::bail!("page inconnue: {page_id}");
        };
        drop(pages);
        self.unfreeze(page_id, &page).await;
        self.touch(page_id);
        page.bring_to_front().await.ok();
        *self.active_page_id.lock().await = Some(page_id.to_string());
        Ok(())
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
        {
            let mut map = self.pages.lock().await;
            map.retain(|k, _| live.contains(k) && !stolen.contains(k));
            for p in pages {
                let id = format!("p{}", p.target_id().inner());
                if !map.contains_key(&id) && self.foreign_owner_of(&p).is_none() {
                    map.insert(id, p.clone());
                    fresh.push(p);
                }
            }
        }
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
    /// visible/au focus alors que l'actif ne l'est pas), on le suit.
    async fn follow_user_tab(&self) {
        let map = self.pages.lock().await.clone();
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

    pub async fn describe_pages(&self) -> Vec<TabInfo> {
        self.sync_pages().await;
        let map = self.pages.lock().await.clone();
        let active = self.active_page_id.lock().await.clone();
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

    pub async fn with_page<F, Fut, T>(&self, page_id: Option<&str>, f: F) -> Result<T>
    where
        F: FnOnce(Page) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let id = match page_id {
            Some(id) => id.to_string(),
            None => {
                self.ensure_active_page().await?;
                self.maybe_sync().await;
                // l'onglet actif a pu changer (suivi de l'utilisateur) ou disparaître
                self.ensure_active_page().await?
            }
        };
        let page = {
            let pages = self.pages.lock().await;
            pages.get(&id).cloned().with_context(|| format!("page inconnue: {id}"))?
        };
        if let Some(pid) = self.foreign_owner_of(&page) {
            anyhow::bail!(
                "l'onglet {id} est utilisé par un autre agent (pid {pid}) : ouvre le tien avec browser_tabs action=new (isolated=true pour des cookies séparés)"
            );
        }
        launcher::claim_tab(&self.profile_dir, &page.target_id().inner().to_string());
        self.unfreeze(&id, &page).await;
        self.touch(&id);
        self.mark_active(&page).await;
        f(page).await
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
