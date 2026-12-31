use crate::process;
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PORT_RANGE_START: u16 = 9222;
const PORT_RANGE_SIZE: u16 = 78; // 9222..=9299

/// Résolution par défaut du navigateur (fenêtre Chrome ET viewport CDP) :
/// 16:9 dense, plus confortable pour l'inspection visuelle et les
/// screenshots qu'un ratio non standard. Le défaut natif de chromiumoxide
/// (Viewport { width: 800, height: 600 }, ratio 4:3) produisait un rendu
/// exigu et un ratio incohérent avec la majorité des apps web modernes
/// pensées pour du 16:9/16:10 — corrigé ici plutôt que laissé au hasard du
/// défaut de la bibliothèque CDP. Configurable via SPECTRA_WINDOW_SIZE
/// ("1920x1080" ou "1600x900"), au format "<largeur>x<hauteur>".
const DEFAULT_WINDOW_WIDTH: u32 = 1920;
const DEFAULT_WINDOW_HEIGHT: u32 = 1080;

/// Parse `SPECTRA_WINDOW_SIZE` (ex: "1600x900") si présent et valide, sinon
/// retombe sur le défaut 1920x1080. Toute valeur malformée (pas de "x",
/// composants non numériques, zéro) est silencieusement ignorée au profit du
/// défaut plutôt que de faire échouer tout le lancement de Chrome pour une
/// variable d'environnement mal formée.
pub fn window_size() -> (u32, u32) {
    std::env::var("SPECTRA_WINDOW_SIZE")
        .ok()
        .and_then(|raw| {
            let (w, h) = raw.split_once(['x', 'X'])?;
            let w: u32 = w.trim().parse().ok()?;
            let h: u32 = h.trim().parse().ok()?;
            (w > 0 && h > 0).then_some((w, h))
        })
        .unwrap_or((DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    /// Tente d'abord un attach sur une instance déjà lancée pour ce projet,
    /// sinon spawn une nouvelle instance.
    Auto,
    /// Force le spawn d'une nouvelle instance (échoue si le port est déjà pris par autre chose).
    Spawn,
    /// Force l'attach (échoue si rien n'écoute sur le port dérivé).
    Attach,
}

pub struct LaunchOutcome {
    pub ws_url: String,
    pub port: u16,
    pub profile_dir: PathBuf,
    pub attached_existing: bool,
    /// Mode réel : `true` aussi quand une fenêtre était demandée sur une machine sans écran.
    pub headless: bool,
    /// Toujours obtenu via `Browser::connect()` désormais (jamais
    /// `Browser::launch()`) — voir la note sur `owns_process` dans
    /// session.rs pour le pourquoi : ce process Rust ne doit JAMAIS posséder
    /// un handle Chrome qui le tuerait à la destruction (kill_on_drop), pour
    /// que plusieurs sessions Claude Code en parallèle sur le même projet
    /// puissent partager un seul Chrome sans qu'un crash de l'une n'emporte
    /// les autres.
    pub browser: chromiumoxide::browser::Browser,
}

/// Dérive un port stable dans [9222, 9299] à partir du chemin absolu du projet,
/// pour permettre plusieurs projets actifs simultanément sans collision.
///
/// Toutes les sessions Claude Code ouvertes sur le MÊME projet dérivent donc
/// le MÊME port et partagent le MÊME Chrome — c'est voulu (évite de spawn un
/// Chrome par session), voir le registre de sessions actives plus bas pour
/// la gestion du cycle de vie partagé qui en découle.
pub fn derive_port(project_key: &str) -> u16 {
    let mut hasher = Sha256::new();
    hasher.update(project_key.as_bytes());
    let digest = hasher.finalize();
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    PORT_RANGE_START + (n % PORT_RANGE_SIZE as u32) as u16
}

pub fn spectra_home() -> PathBuf {
    let base = dirs_local_appdata();
    base.join("Spectra")
}

fn dirs_local_appdata() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library").join("Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    #[cfg(not(any(windows, unix)))]
    let base: Option<PathBuf> = None;

    // Never leave browser profiles in the caller's source repository.
    base.filter(|path| path.is_absolute()).unwrap_or_else(std::env::temp_dir)
}

pub fn profile_dir_for(project_key: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(project_key.as_bytes());
    let digest = hasher.finalize();
    let short_hash = hex_prefix(&digest, 12);
    spectra_home().join("profiles").join(short_hash)
}

fn hex_prefix(bytes: &[u8], nchars: usize) -> String {
    let mut s = String::new();
    for b in bytes {
        if s.len() >= nchars {
            break;
        }
        s.push_str(&format!("{:02x}", b));
    }
    s.truncate(nchars);
    s
}

async fn probe_existing(port: u16) -> Option<String> {
    let url = format!("http://127.0.0.1:{port}/json/version");
    let client = reqwest_or_none()?;
    let resp = client.get(&url).timeout(Duration::from_millis(600)).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    body.get("webSocketDebuggerUrl")?.as_str().map(|s| s.to_string())
}

fn reqwest_or_none() -> Option<reqwest::Client> {
    Some(reqwest::Client::new())
}

// ════════════════════════════════════════════════════════════════════════════
// Registre de sessions actives — support multi-session Claude Code parallèle
//
// Plusieurs process spectra-server.exe (un par session Claude Code) peuvent
// être attachés au même Chrome partagé (même projet → même port dérivé, voir
// derive_port). Historiquement, seule la session qui avait *spawné* Chrome
// possédait un handle chromiumoxide::Browser avec kill_on_drop=true : si
// cette session mourait pour n'importe quelle raison (crash, fermeture,
// déconnexion MCP), Chrome mourait avec elle et TOUTES les autres sessions
// attachées au même navigateur perdaient instantanément leur navigateur —
// symptôme observé : "MCP server spectra disconnected" simultané sur
// plusieurs sessions Claude Code en parallèle.
//
// Fix : plus aucun process Rust ne possède jamais un Child Chrome tueur (voir
// spawn_chrome — le process OS est détaché explicitement du cycle de vie
// Rust via mem::forget après extraction du PID). À la place, chaque session
// active dépose un marqueur fichier `profile_dir/.sessions/<pid_spectra>` à
// l'attache, et le retire à la fin (Drop de BrowserSession). Le kill réel de
// Chrome (taskkill /T /F sur le PID persisté dans `profile_dir/chrome.pid`)
// n'est déclenché QUE par la DERNIÈRE session à se détacher (registre vide
// après retrait) — peu importe laquelle des N sessions a techniquement
// spawné Chrome à l'origine.
// ════════════════════════════════════════════════════════════════════════════

fn sessions_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(".sessions")
}

fn chrome_pid_file(profile_dir: &Path) -> PathBuf {
    profile_dir.join("chrome.pid")
}

/// Enregistre CE process (son PID) comme session active sur ce profil.
/// Appelé par BrowserSession::launch, que la session vienne de spawn Chrome
/// ou de s'y attacher — les deux cas sont désormais traités identiquement
/// pour la responsabilité de nettoyage (voir le module doc ci-dessus).
pub fn register_active_session(profile_dir: &Path) -> Result<()> {
    let dir = sessions_dir(profile_dir);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("création du registre de sessions {}", dir.display()))?;
    let marker = dir.join(std::process::id().to_string());
    std::fs::write(&marker, "")?;
    Ok(())
}

/// Retire le marqueur de CE process, PUIS purge tout marqueur restant dont le
/// PID ne correspond plus à un process vivant. Retourne `true` si plus aucune
/// session réellement vivante n'est active sur ce profil après cette purge —
/// dans ce cas l'appelant est responsable de tuer le Chrome partagé via
/// `kill_shared_chrome`.
///
/// La purge des PID morts est indispensable : un process tué brutalement
/// (`taskkill /F`, OOM, crash) ne passe jamais par son propre Drop, donc son
/// marqueur reste orphelin dans le registre. Sans cette purge, un seul crash
/// de session suffirait à ce que plus AUCUNE session future — même la vraie
/// dernière à se détacher proprement — ne se croie jamais "seule", et Chrome
/// resterait indéfiniment orphelin (fuite constatée en test réel : un kill
/// brutal de A laisse `.sessions/<pid_A>` en place ; B, seule survivante et
/// se fermant proprement ensuite, voyait à tort ce marqueur zombie et ne
/// tuait jamais Chrome).
pub fn deregister_session_and_check_last(profile_dir: &Path) -> bool {
    let dir = sessions_dir(profile_dir);
    let marker = dir.join(std::process::id().to_string());
    let _ = std::fs::remove_file(&marker);

    let Ok(entries) = std::fs::read_dir(&dir) else {
        // Registre illisible/absent : best-effort, on considère qu'on est
        // seul plutôt que de fuiter Chrome indéfiniment.
        return true;
    };

    let mut any_alive = false;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let pid_str = file_name.to_string_lossy();
        if spectra_alive(&pid_str) {
            any_alive = true;
        } else {
            // Marqueur zombie (process mort sans passer par son Drop) : on
            // le purge au passage, ça évite de refaire ce travail à chaque
            // appel futur.
            let _ = std::fs::remove_file(entry.path());
        }
    }
    !any_alive
}

// ── Onglets : un agent = son onglet ──
//
// Plusieurs agents (un process spectra-server chacun) partagent UN seul Chrome. Pour
// qu'ils ne se volent pas l'onglet, chaque onglet utilisé est « loué » par un process :
// `profile_dir/tab-owners.json` : { target_id: pid }. Un onglet loué par un process
// VIVANT autre que nous n'est ni adopté ni suivi ; un onglet de l'utilisateur (jamais
// loué) reste adoptable par le premier agent qui s'en sert.

fn owners_file(profile_dir: &Path) -> PathBuf {
    profile_dir.join("tab-owners.json")
}

fn read_owners(profile_dir: &Path) -> std::collections::HashMap<String, u32> {
    std::fs::read_to_string(owners_file(profile_dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_owners(profile_dir: &Path, map: &std::collections::HashMap<String, u32>) {
    let _ = std::fs::write(owners_file(profile_dir), serde_json::to_string(map).unwrap_or_default());
}

/// Loue l'onglet à CE process (sans effet s'il est déjà à un autre process vivant).
pub fn claim_tab(profile_dir: &Path, target_id: &str) {
    let mut m = read_owners(profile_dir);
    let me = std::process::id();
    match m.get(target_id) {
        Some(p) if *p != me && spectra_alive(&p.to_string()) => {}
        _ => {
            m.insert(target_id.to_string(), me);
            write_owners(profile_dir, &m);
        }
    }
}

/// Rend un onglet (fermé) ou tous ceux de CE process (fin de session).
pub fn release_tabs(profile_dir: &Path, only: Option<&str>) {
    let mut m = read_owners(profile_dir);
    let me = std::process::id();
    let before = m.len();
    m.retain(|t, p| !(*p == me && only.map_or(true, |o| o == t)));
    if m.len() != before {
        write_owners(profile_dir, &m);
    }
}

// ── Onglets CRÉÉS par Spectra (jamais ceux de l'utilisateur) ──
// `profile_dir/tab-created.json` : { target_id: pid du créateur }. Sert au ramasse-miettes d'orphelins :
// un onglet créé par un process disparu est fermé ; un onglet que l'utilisateur a ouvert n'y figure
// jamais, donc n'est jamais fermé d'office.

fn created_file(profile_dir: &Path) -> PathBuf {
    profile_dir.join("tab-created.json")
}

fn read_created(profile_dir: &Path) -> std::collections::HashMap<String, u32> {
    std::fs::read_to_string(created_file(profile_dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn mark_created(profile_dir: &Path, target_id: &str) {
    let mut m = read_created(profile_dir);
    m.insert(target_id.to_string(), std::process::id());
    let _ = std::fs::write(created_file(profile_dir), serde_json::to_string(&m).unwrap_or_default());
}

/// Onglets créés par un process qui n'existe plus (hors nous).
pub fn dead_created_tabs(profile_dir: &Path, cache: &mut std::collections::HashMap<u32, (bool, std::time::Instant)>) -> Vec<String> {
    let me = std::process::id();
    let now = std::time::Instant::now();
    read_created(profile_dir)
        .into_iter()
        .filter(|(_, p)| *p != me)
        .filter(|(_, p)| {
            let alive = match cache.get(p) {
                Some((a, t)) if now.duration_since(*t) < Duration::from_secs(10) => *a,
                _ => {
                    let a = spectra_alive(&p.to_string());
                    cache.insert(*p, (a, now));
                    a
                }
            };
            !alive
        })
        .map(|(t, _)| t)
        .collect()
}

/// Oublie ces onglets dans les deux registres (fermés, ou disparus).
pub fn drop_tab_entries(profile_dir: &Path, ids: &[String]) {
    let mut c = read_created(profile_dir);
    let before = c.len();
    c.retain(|t, _| !ids.contains(t));
    if c.len() != before {
        let _ = std::fs::write(created_file(profile_dir), serde_json::to_string(&c).unwrap_or_default());
    }
    let mut o = read_owners(profile_dir);
    let before = o.len();
    o.retain(|t, _| !ids.contains(t));
    if o.len() != before {
        write_owners(profile_dir, &o);
    }
}

/// PID du process vivant, autre que nous, qui loue cet onglet.
pub fn foreign_owner(profile_dir: &Path, target_id: &str, cache: &mut std::collections::HashMap<u32, (bool, std::time::Instant)>) -> Option<u32> {
    let p = *read_owners(profile_dir).get(target_id)?;
    if p == std::process::id() {
        return None;
    }
    let now = std::time::Instant::now();
    let alive = match cache.get(&p) {
        Some((a, t)) if now.duration_since(*t) < Duration::from_secs(10) => *a,
        _ => {
            let a = spectra_alive(&p.to_string());
            cache.insert(p, (a, now));
            a
        }
    };
    alive.then_some(p)
}

/// Persiste le PID du process Chrome partagé (appelé une seule fois, par la
/// session qui vient de le spawn) pour que N'IMPORTE QUELLE session future —
/// pas seulement celle qui a spawné — puisse le tuer si elle se retrouve
/// être la dernière à se détacher.
fn write_chrome_pid(profile_dir: &Path, pid: u32) -> Result<()> {
    std::fs::write(chrome_pid_file(profile_dir), pid.to_string())
        .with_context(|| format!("écriture de {}", chrome_pid_file(profile_dir).display()))
}

fn chrome_port_file(profile_dir: &Path) -> PathBuf {
    profile_dir.join("chrome.port")
}

/// Port du Chrome que Spectra a lancé pour ce profil : le port dérivé d'habitude, un autre s'il était pris.
fn read_chrome_port(profile_dir: &Path) -> Option<u16> {
    std::fs::read_to_string(chrome_port_file(profile_dir)).ok()?.trim().parse().ok()
}

fn read_chrome_pid(profile_dir: &Path) -> Option<u32> {
    std::fs::read_to_string(chrome_pid_file(profile_dir)).ok()?.trim().parse().ok()
}

/// Tue le Chrome partagé de ce profil (arbre de process complet) et nettoie
/// les fichiers de bookkeeping. Safe à appeler même si Chrome est déjà mort
/// ou si son PID a été repris par un autre programme (voir process.rs) — best-effort par design.
pub fn kill_shared_chrome(profile_dir: &Path) {
    if let Some(pid) = read_chrome_pid(profile_dir) {
        process::kill_chrome_of(pid, profile_dir);
    }
    let _ = std::fs::remove_file(chrome_pid_file(profile_dir));
    let _ = std::fs::remove_file(chrome_port_file(profile_dir));
    let _ = std::fs::remove_file(profile_dir.join(".lock"));
}

/// Un autre serveur vivant utilise-t-il ce Chrome ?
pub fn shared_with_others(profile_dir: &Path) -> bool {
    let me = std::process::id().to_string();
    std::fs::read_dir(sessions_dir(profile_dir))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).any(|p| p != me && spectra_alive(&p)))
        .unwrap_or(false)
}

/// Attend la fin du Chrome de ce profil. `false` s'il vit encore après `max`.
pub async fn wait_chrome_exit(profile_dir: &Path, max: Duration) -> bool {
    let Some(pid) = read_chrome_pid(profile_dir) else { return true };
    let deadline = tokio::time::Instant::now() + max;
    while process::is_chrome_of(pid, profile_dir) {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    true
}

/// Balaie tous les profils Spectra connus et tue tout Chrome dont le PID
/// persisté est encore vivant mais dont AUCUN marqueur de session n'est
/// vivant (`.sessions/` vide/absent, ou tous ses marqueurs pointent vers des
/// PID morts) — auto-guérison des orphelins laissés par un hard-kill du
/// DERNIER spectra-server.exe attaché à ce profil (crash, `taskkill /F`,
/// panne électrique, ou simplement un process wrapper qui tue son enfant
/// sans lui laisser le temps de fermer stdin proprement — reproduit en test
/// réel via un harnais Node `process.kill()`). `Drop` ne peut par
/// construction JAMAIS s'exécuter sur un process tué de force : aucun code
/// Rust ne peut réagir à `TerminateProcess`/SIGKILL, donc le seul moyen de
/// nettoyer ce cas précis est de le détecter a posteriori, au prochain
/// démarrage d'un serveur — exactement ce que fait cette fonction, appelée
/// une fois au tout début de `main()`. Best-effort total : toute erreur de
/// lecture/parsing sur un profil individuel est ignorée plutôt que de faire
/// échouer le balayage complet pour un profil corrompu.
pub fn sweep_orphaned_chromes() {
    let profiles_root = spectra_home().join("profiles");
    let Ok(entries) = std::fs::read_dir(&profiles_root) else { return };

    for entry in entries.flatten() {
        let profile_dir = entry.path();
        if !profile_dir.is_dir() {
            continue;
        }
        let Some(chrome_pid) = read_chrome_pid(&profile_dir) else { continue };
        if !process::is_chrome_of(chrome_pid, &profile_dir) {
            // Chrome déjà mort de toute façon (fermé normalement, ou tué par
            // un autre moyen) — juste nettoyer le fichier résiduel.
            let _ = std::fs::remove_file(chrome_pid_file(&profile_dir));
            continue;
        }

        let any_session_alive = std::fs::read_dir(sessions_dir(&profile_dir))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    // au démarrage nous n'avons encore aucune session : un marqueur à NOTRE PID date
                    // d'une vie précédente (conteneur redémarré : les PID repartent de 1)
                    .any(|pid| pid != std::process::id().to_string() && spectra_alive(&pid))
            })
            .unwrap_or(false);

        if !any_session_alive {
            tracing::info!(
                "sweep: Chrome orphelin détecté sur le profil {} (pid {chrome_pid}, aucune session vivante) — nettoyage",
                profile_dir.display()
            );
            kill_shared_chrome(&profile_dir);
        }
    }
}

fn acquire_lock(profile_dir: &Path, port: u16) -> Result<()> {
    let lock_path = profile_dir.join(".lock");
    if lock_path.exists() {
        if let Ok(existing_pid) = std::fs::read_to_string(&lock_path) {
            if existing_pid.trim() != std::process::id().to_string() && spectra_alive(existing_pid.trim()) {
                bail!(
                    "un autre spectra-server (pid {}) gère déjà le port {} pour ce profil — attache-toi plutôt qu'un nouveau spawn",
                    existing_pid.trim(),
                    port
                );
            }
        }
    }
    std::fs::write(&lock_path, std::process::id().to_string())?;
    Ok(())
}

/// Ce profil a-t-il un Chrome lancé par Spectra et encore vivant ?
fn is_spectra_chrome(profile_dir: &Path) -> bool {
    read_chrome_pid(profile_dir).is_some_and(|p| process::is_chrome_of(p, profile_dir))
}

pub fn process_alive(pid: &str) -> bool {
    pid.parse().is_ok_and(process::alive)
}

/// Marqueur de session, verrou ou propriétaire d'onglet : un PID repris par un autre programme ne compte pas.
fn spectra_alive(pid: &str) -> bool {
    pid.parse().is_ok_and(process::is_live_spectra)
}

/// Emplacements standards où chercher un exécutable Chrome/Chromium sur
/// Windows, utilisés pour un diagnostic précoce (voir `spawn_chrome`) — ce
/// n'est pas exhaustif (chromiumoxide fait sa propre détection en interne),
/// juste de quoi produire un message d'erreur actionnable si aucun n'existe.
#[cfg(windows)]
const CHROME_CANDIDATE_PATHS: &[&str] = &[
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files\Chromium\Application\chrome.exe",
];

#[cfg(windows)]
fn any_chrome_found(explicit: Option<&Path>) -> bool {
    if let Some(p) = explicit {
        return p.exists();
    }
    if let Ok(custom) = std::env::var("SPECTRA_CHROME_PATH") {
        if Path::new(&custom).exists() {
            return true;
        }
    }
    CHROME_CANDIDATE_PATHS.iter().any(|p| Path::new(p).exists())
}

#[cfg(not(windows))]
fn any_chrome_found(_explicit: Option<&Path>) -> bool {
    // Sur macOS/Linux, on laisse chromiumoxide faire sa détection standard
    // (PATH, emplacements usuels) sans dupliquer sa logique ici — ce garde-fou
    // reste spécifique à Windows où le projet a été développé et testé.
    true
}

/// Sans écran, une fenêtre est impossible : Chrome mourrait aussitôt. `SPECTRA_HEADLESS=1` force le mode sans fenêtre.
fn effective_headless(asked: bool) -> bool {
    let forced = std::env::var("SPECTRA_HEADLESS").as_deref() == Ok("1");
    #[cfg(all(unix, not(target_os = "macos")))]
    let no_display = ["DISPLAY", "WAYLAND_DISPLAY"].iter().all(|v| std::env::var_os(v).is_none_or(|s| s.is_empty()));
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let no_display = false;
    asked || forced || no_display
}

/// Verrou de profil de Chrome (`SingletonLock` -> `<machine>-<pid>`) laissé par un arrêt brutal. Un
/// conteneur recréé change de nom de machine : Chrome refuserait alors le profil « utilisé par un autre
/// ordinateur ». Retiré seulement si son Chrome n'existe plus ; d'une autre machine, seulement en
/// conteneur (`SPECTRA_CONTAINER=1`), où le volume n'appartient qu'à nous.
#[cfg(unix)]
fn clear_stale_singleton(profile_dir: &Path) {
    let lock = profile_dir.join("SingletonLock");
    let Ok(target) = std::fs::read_link(&lock) else { return };
    let target = target.to_string_lossy().into_owned();
    let Some((host, pid)) = target.rsplit_once('-') else { return };
    let mut buf = [0u8; 256];
    // SAFETY : tampon et taille valides ; la fin de chaîne est cherchée dans ses bornes.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let here = String::from_utf8_lossy(&buf[..buf.iter().position(|b| *b == 0).unwrap_or(buf.len())]).into_owned();
    let stale = if ok && host == here {
        !pid.parse().is_ok_and(|p| process::is_chrome_of(p, profile_dir))
    } else {
        std::env::var("SPECTRA_CONTAINER").as_deref() == Ok("1")
    };
    if stale {
        for f in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
            let _ = std::fs::remove_file(profile_dir.join(f));
        }
    }
}

/// Dernières lignes de stderr de Chrome : la vraie cause quand il refuse de démarrer.
type ChromeLog = std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>;

enum ChromeSays {
    Listening(String),
    PortTaken,
}

/// Lit stderr de Chrome tant qu'il vit. Indispensable : un tube que personne ne lit se remplit, et Chrome
/// se fige à la prochaine ligne écrite. Chrome y annonce aussi l'adresse de pilotage, donc celle de CE Chrome
/// et pas d'un autre qui répondrait sur le même port.
fn drain_stderr<R: futures::AsyncRead + Unpin + Send + 'static>(stderr: R) -> (tokio::sync::mpsc::UnboundedReceiver<ChromeSays>, ChromeLog) {
    use futures::AsyncBufReadExt;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let log = ChromeLog::default();
    let sink = log.clone();
    tokio::spawn(async move {
        let mut reader = futures::io::BufReader::new(stderr);
        let mut raw = Vec::new();
        while matches!(reader.read_until(b'\n', &mut raw).await, Ok(n) if n > 0) {
            let line = String::from_utf8_lossy(&raw).trim().to_string();
            raw.clear();
            if let Some(url) = line.strip_prefix("DevTools listening on ") {
                let _ = tx.send(ChromeSays::Listening(url.trim().to_string()));
            } else if line.contains("Cannot start http server for devtools") {
                let _ = tx.send(ChromeSays::PortTaken);
            }
            if let Ok(mut l) = sink.lock() {
                if l.len() >= 12 {
                    l.pop_front();
                }
                l.push_back(line.chars().take(300).collect());
            }
        }
    });
    (rx, log)
}

fn port_of(ws_url: &str) -> Option<u16> {
    url::Url::parse(ws_url).ok()?.port()
}

/// Quand 127.0.0.1 est pris, Chrome sans fenêtre écoute sur `[::1]` avec le MÊME numéro de port. On ne retient
/// que le numéro : le prochain agent se rattacherait à 127.0.0.1, donc au Chrome d'un autre projet.
fn on_ipv4_loopback(ws_url: &str) -> bool {
    url::Url::parse(ws_url).is_ok_and(|u| u.host_str() == Some("127.0.0.1"))
}

/// Lance Chrome comme process DÉTACHÉ du cycle de vie de ce process Rust, se
/// connecte via CDP, et retourne un `Browser` obtenu par `connect()` (jamais
/// `launch()`) — voir le module doc du registre de sessions plus haut pour
/// le pourquoi. Construit la config via `BrowserConfig` (mêmes flags/args
/// qu'avant, DEFAULT_ARGS chromiumoxide inclus), utilise
/// `BrowserConfig::launch()` (bas niveau, retourne juste un Child) pour
/// obtenir le PID réel, PUIS `mem::forget` ce Child immédiatement après
/// extraction du PID pour empêcher son kill_on_drop (mis à `true` en interne
/// par chromiumoxide pour tout process qu'elle spawn, confirmé en lisant
/// chromiumoxide::async_process::Command::new) de jamais s'exécuter — le
/// process OS Chrome devient alors totalement indépendant de ce Rust process,
/// géré uniquement par notre propre registre de sessions + kill_shared_chrome.
async fn spawn_chrome(
    port: u16,
    profile_dir: &Path,
    headless: bool,
    chrome_binary: Option<&Path>,
    minimized: bool,
) -> Result<(chromiumoxide::browser::Browser, String, u16)> {
    use chromiumoxide::browser::BrowserConfig;

    if !any_chrome_found(chrome_binary) {
        bail!(
            "Chrome introuvable. Spectra pilote Chrome via CDP et a besoin d'une installation \
             existante — installez Google Chrome (https://www.google.com/chrome/) ou définissez \
             la variable d'environnement SPECTRA_CHROME_PATH vers votre binaire Chrome/Chromium \
             (ex: SPECTRA_CHROME_PATH=C:\\chemin\\vers\\chrome.exe)."
        );
    }

    let stealth = std::env::var("SPECTRA_STEALTH").as_deref() == Ok("1");
    let explicit_size = std::env::var("SPECTRA_WINDOW_SIZE").is_ok();
    let (window_w, window_h) = window_size();

    let mut args = vec![
        format!("--remote-debugging-port={port}"),
        // le port de pilotage n'écoute que sur cette machine (jamais sur le réseau)
        "--remote-debugging-address=127.0.0.1".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        // Pas de bandeau « Chrome est contrôlé par un logiciel de test
        // automatisé » : il vient de `--enable-automation`, retiré dans tous
        // les cas (voir `disable_default_args` plus bas). Le pilotage passe
        // par CDP, que ce drapeau ne conditionne pas.
        "--disable-infobars".to_string(),
        "--disable-session-crashed-bubble".to_string(),
        "--hide-crash-restore-bubble".to_string(),
        "--disable-save-password-bubble".to_string(),
        "--no-service-autorun".to_string(),
        // Aucun bandeau « flag de ligne de commande non pris en charge » (il prend de la place
        // et masque le haut des pages) : ce drapeau supprime ces avertissements.
        "--test-type=webdriver".to_string(),
    ];
    // Fenêtre : maximisée par défaut. Une taille n'est imposée que si
    // SPECTRA_WINDOW_SIZE est posé explicitement, ou en headless (aucun écran).
    if headless || explicit_size {
        args.push(format!("--window-size={window_w},{window_h}"));
        args.push("--window-position=0,0".to_string());
    } else if minimized {
        // Pré-chauffage : aucune fenêtre ne surgit tant que personne ne s'en sert.
        args.push("--start-minimized".to_string());
    } else {
        args.push("--start-maximized".to_string());
    }
    if stealth {
        args.push("--disable-blink-features=AutomationControlled".to_string());
        if let Ok(ua) = std::env::var("SPECTRA_USER_AGENT") {
            args.push(format!("--user-agent={ua}"));
        }
    }
    // Un seul `--disable-features` : Chrome ne retient que le DERNIER quand le
    // drapeau est répété (l'ancien code en posait trois, deux étaient perdus).
    let mut disabled_features = vec!["TranslateUI", "Translate", "MediaRouter", "OptimizationHints"];
    if !stealth {
        disabled_features.extend(["BackForwardCache", "AcceptCHFrame", "PrivacySandboxSettings4"]);
    }
    // Choix du propriétaire seulement : lire les iframes d'un autre site (voir frames.rs).
    if crate::frames::read_all() {
        disabled_features.extend(["IsolateOrigins", "site-per-process"]);
        args.push("--disable-site-isolation-trials".to_string());
    }
    args.push(format!("--disable-features={}", disabled_features.join(",")));

    if std::env::var("SPECTRA_MINIMAL_CHROME").as_deref() != Ok("0") && !stealth {
        args.extend([
            "--disable-notifications".to_string(),
            "--disable-domain-reliability".to_string(),
            "--no-pings".to_string(),
        ]);
        // GPU coupé seulement en headless : avec une vraie fenêtre on garde
        // l'accélération, sinon le rendu est lent.
        if headless {
            args.extend(["--disable-gpu".to_string(), "--disable-software-rasterizer".to_string()]);
        }
    }
    // Drapeaux de stabilité des DEFAULT_ARGS de chromiumoxide, SANS
    // `--enable-automation`.
    args.extend(
        [
            "--disable-background-networking",
            "--enable-features=NetworkService,NetworkServiceInProcess",
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
            "--disable-breakpad",
            "--disable-client-side-phishing-detection",
            "--disable-component-extensions-with-background-pages",
            "--disable-default-apps",
            "--disable-dev-shm-usage",
            "--disable-extensions",
            "--disable-hang-monitor",
            "--disable-ipc-flooding-protection",
            "--disable-popup-blocking",
            "--disable-prompt-on-repost",
            "--disable-renderer-backgrounding",
            "--disable-sync",
            "--force-color-profile=srgb",
            "--metrics-recording-only",
            "--password-store=basic",
            "--use-mock-keychain",
            "--lang=fr-FR",
            // Langues annoncées (en-tête Accept-Language et navigator.languages) fixées au
            // lancement : plus de setUserAgentOverride par onglet (voir session.rs).
            "--accept-lang=fr-FR,fr,en",
        ]
        .map(String::from),
    );
    // `disable_default_args` retire TOUS les DEFAULT_ARGS (dont
    // `--enable-automation`) ; on a ré-ajouté ci-dessus ceux qui servent.
    // Ni `.window_size()` ni `.viewport()` : la page suit la vraie taille de
    // la fenêtre (un viewport imposé la figerait).
    let mut builder = BrowserConfig::builder()
        .user_data_dir(profile_dir)
        .port(port)
        .args(args)
        .disable_default_args();

    if !headless {
        builder = builder.with_head();
    }
    // Le bac à sable de Chrome reste actif par défaut : le couper est un choix explicite du propriétaire.
    if std::env::var("SPECTRA_NO_SANDBOX").as_deref() == Ok("1") {
        builder = builder.no_sandbox();
    }
    let effective_chrome_path = chrome_binary
        .map(|p| p.to_path_buf())
        .or_else(|| std::env::var("SPECTRA_CHROME_PATH").ok().map(PathBuf::from));
    if let Some(bin) = &effective_chrome_path {
        builder = builder.chrome_executable(bin);
    }

    let config = builder.build().map_err(|e| anyhow::anyhow!("config chromiumoxide invalide: {e}"))?;

    // Spawn bas niveau (BrowserConfig::launch, PAS Browser::launch) : on ne
    // veut que le process OS + son PID, jamais un handle Rust qui le tuerait
    // à sa destruction. `Child` retourné a kill_on_drop=true en interne
    // (comportement chromiumoxide) — neutralisé juste après via mem::forget.
    let mut chrome_child = config.launch().with_context(|| {
        format!(
            "échec du démarrage de Chrome sur le port {port}. Causes possibles : \
             port déjà utilisé par un autre process (relancez ou changez de projet), \
             profil verrouillé par une instance Chrome zombie (voir scripts/kill-all-spectra.ps1 \
             pour nettoyer), ou permissions insuffisantes sur {}.",
            profile_dir.display()
        )
    })?;

    let pid = chrome_child.as_mut_inner().id();
    write_chrome_pid(profile_dir, pid)?;
    let (mut says, log) = match chrome_child.stderr.take() {
        Some(e) => drain_stderr(e),
        None => (tokio::sync::mpsc::unbounded_channel().1, ChromeLog::default()),
    };

    let launch_timeout = Duration::from_secs(20);
    let deadline = tokio::time::Instant::now() + launch_timeout;
    let mut port_taken = false;
    let outcome = loop {
        match tokio::time::timeout(Duration::from_millis(100), says.recv()).await {
            Ok(Some(ChromeSays::Listening(url))) if port != 0 && !on_ipv4_loopback(&url) => {
                port_taken = true;
                break Err(format!("le port {port} vient d'être pris : Chrome s'est rabattu sur {url}"));
            }
            Ok(Some(ChromeSays::Listening(url))) => break Ok(url),
            Ok(Some(ChromeSays::PortTaken)) => {
                port_taken = true;
                break Err(format!("le port {port} vient d'être pris par un autre programme"));
            }
            // stderr fermé : on ne tourne pas à vide en attendant la suite
            Ok(None) => tokio::time::sleep(Duration::from_millis(100)).await,
            Err(_) => {}
        }
        // Chrome mort-né (pas d'écran, bac à sable impossible, profil verrouillé) : on le dit tout de
        // suite au lieu d'attendre le délai. Sous Windows, chrome.exe peut passer la main et se terminer.
        if cfg!(unix) {
            if let Ok(Some(status)) = chrome_child.try_wait() {
                break Err(format!("Chrome s'est arrêté dès le lancement ({status})"));
            }
        } else if port != 0 {
            // Windows : repli historique, au cas où stderr ne dirait rien
            if let Some(url) = probe_existing(port).await {
                break Ok(url);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            break Err(format!("Chrome a démarré (pid {pid}) mais n'a pas ouvert son port de pilotage en {} s", launch_timeout.as_secs()));
        }
    };

    // Détache le process OS du cycle de vie de ce Child Rust : `mem::forget`
    // saute son Drop (donc son kill_on_drop) sans jamais toucher au process
    // réel — Chrome continue de tourner en arrière-plan, géré désormais
    // exclusivement par notre registre de sessions + kill_shared_chrome.
    std::mem::forget(chrome_child);

    let ws_url = match outcome {
        Ok(url) => url,
        // Port pris entre notre vérification et le démarrage de Chrome (deux projets lancés ensemble) :
        // on recommence une fois en laissant Chrome choisir.
        Err(_) if port_taken && port != 0 => {
            kill_shared_chrome(profile_dir);
            acquire_lock(profile_dir, 0)?;
            return Box::pin(spawn_chrome(0, profile_dir, headless, chrome_binary, minimized)).await;
        }
        Err(why) => {
            tokio::time::sleep(Duration::from_millis(50)).await; // laisse arriver les dernières lignes
            kill_shared_chrome(profile_dir);
            let lines: Vec<String> = log.lock().map(|l| l.iter().filter(|x| !x.is_empty()).cloned().collect()).unwrap_or_default();
            let hint = launch_hint(&lines.join("\n"));
            bail!("{why}.{hint}\nDernières lignes de Chrome :\n{}", if lines.is_empty() { "(aucune)".to_string() } else { lines.join("\n") });
        }
    };
    let port = port_of(&ws_url).unwrap_or(port);
    let _ = std::fs::write(chrome_port_file(profile_dir), port.to_string());

    let (browser, handler) = chromiumoxide::browser::Browser::connect(ws_url.clone())
        .await
        .context("connexion CDP au Chrome fraîchement lancé")?;
    spawn_handler_pump(handler);
    Ok((browser, ws_url, port))
}

/// Que faire, d'après ce que Chrome a écrit avant de s'arrêter ?
fn launch_hint(log: &str) -> &'static str {
    if log.contains("Running as root without --no-sandbox") || log.contains("No usable sandbox") || log.contains("Operation not permitted") && log.contains("sandbox") {
        " Son bac à sable ne peut pas démarrer ici : lance Spectra sans être root et, en conteneur, avec le profil \
         docker/seccomp-chrome.json (docs/CONTAINER.md). En dernier recours : SPECTRA_NO_SANDBOX=1."
    } else if log.contains("Missing X server") || log.contains("cannot open display") || log.contains("platform failed to initialize") {
        " L'écran annoncé par DISPLAY ne répond pas : SPECTRA_HEADLESS=1 pour s'en passer."
    } else if log.contains("profile appears to be in use") {
        " Ce profil est déjà ouvert par un autre Chrome."
    } else {
        ""
    }
}

/// Maximise la fenêtre et la met au premier plan (une seule fois, au
/// lancement d'un Chrome avec fenêtre). Désactivable : SPECTRA_FOCUS=0.
/// Best effort : jamais une erreur bloquante.
pub async fn foreground_window(browser: &chromiumoxide::browser::Browser, headless: bool) {
    use chromiumoxide::cdp::browser_protocol::browser::{
        Bounds, GetWindowForTargetParams, SetWindowBoundsParams, WindowState,
    };
    if headless || std::env::var("SPECTRA_FOCUS").as_deref() == Ok("0") {
        return;
    }
    let Ok(pages) = browser.pages().await else { return };
    let Some(page) = pages.first() else { return };
    if let Ok(w) = page.execute(GetWindowForTargetParams::default()).await {
        // minimisée → normale → maximisée (Chrome refuse le saut direct)
        let id = w.result.window_id.clone();
        let normal = Bounds { window_state: Some(WindowState::Normal), ..Default::default() };
        let _ = page.execute(SetWindowBoundsParams::new(id.clone(), normal)).await;
        let max = Bounds { window_state: Some(WindowState::Maximized), ..Default::default() };
        let _ = page.execute(SetWindowBoundsParams::new(id, max)).await;
    }
    let _ = page.bring_to_front().await;
}

/// Pompe les évènements CDP (navigation, réseau, console) en tâche de fond
/// pendant toute la vie de la connexion — nécessaire pour CHAQUE `connect()`
/// (spawn fraîchement détaché ou attach sur une instance déjà tournante),
/// sinon tout appel CDP se bloque puis échoue en "send failed because
/// receiver is gone" dès que le canal interne se ferme faute de lecteur.
fn spawn_handler_pump(handler: chromiumoxide::Handler) {
    tokio::spawn(async move {
        use futures::StreamExt;
        let mut handler = handler;
        while handler.next().await.is_some() {}
    });
}

/// Lance ou rattache Chrome pour un projet donné.
/// `project_key` est typiquement le chemin absolu canonique du dossier projet.
pub async fn launch_or_attach(
    project_key: &str,
    mode: LaunchMode,
    headless: bool,
    chrome_binary: Option<&Path>,
) -> Result<LaunchOutcome> {
    launch_or_attach_ex(project_key, mode, headless, chrome_binary, false).await
}

/// Comme `launch_or_attach`, avec `minimized` : fenêtre démarrée réduite
/// (pré-chauffage, voir server.rs).
pub async fn launch_or_attach_ex(
    project_key: &str,
    mode: LaunchMode,
    headless: bool,
    chrome_binary: Option<&Path>,
    minimized: bool,
) -> Result<LaunchOutcome> {
    let derived = derive_port(project_key);
    let profile_dir = profile_dir_for(project_key);
    let headless = effective_headless(headless);

    if mode != LaunchMode::Spawn {
        // Mode auto : on ne s'attache qu'à un Chrome que Spectra a lui-même lancé pour ce profil (process
        // vivant dont la ligne de commande porte ce profil). Un autre Chrome sur le même port (celui de
        // l'utilisateur, ou celui d'un autre projet : deux projets peuvent dériver le même port) n'est
        // jamais piloté sans mode=attach ou SPECTRA_ATTACH_ANY=1 ; le nôtre démarre alors sur un port libre.
        let ours = is_spectra_chrome(&profile_dir);
        let allowed = ours || mode == LaunchMode::Attach || std::env::var("SPECTRA_ATTACH_ANY").as_deref() == Ok("1");
        let port = if ours { read_chrome_port(&profile_dir).unwrap_or(derived) } else { derived };
        let found = if allowed { probe_existing(port).await } else { None };
        if let Some(ws_url) = found {
            let (browser, handler) = chromiumoxide::browser::Browser::connect(ws_url.clone())
                .await
                .context("attach sur l'instance Chrome existante")?;
            spawn_handler_pump(handler);
            return Ok(LaunchOutcome { ws_url, port, profile_dir, attached_existing: true, headless, browser });
        }
        if mode == LaunchMode::Attach {
            bail!("aucune instance Chrome trouvée sur le port {port} pour ce projet (mode attach strict)");
        }
    }

    std::fs::create_dir_all(&profile_dir)
        .with_context(|| format!("création du profil {}", profile_dir.display()))?;

    acquire_lock(&profile_dir, derived)?;
    #[cfg(unix)]
    clear_stale_singleton(&profile_dir);

    // Port dérivé s'il est libre, sinon 0 : Chrome en choisit un, sans course possible.
    let port = if std::net::TcpListener::bind(("127.0.0.1", derived)).is_ok() { derived } else { 0 };
    let (browser, ws_url, port) = spawn_chrome(port, &profile_dir, headless, chrome_binary, minimized).await?;
    Ok(LaunchOutcome {
        ws_url,
        port,
        profile_dir,
        attached_existing: false,
        headless,
        browser,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_is_alive() {
        assert!(process_alive(&std::process::id().to_string()));
    }

    #[test]
    fn repli_ipv6_de_chrome_reconnu() {
        assert!(on_ipv4_loopback("ws://127.0.0.1:9292/devtools/browser/x"));
        assert!(!on_ipv4_loopback("ws://[::1]:9292/devtools/browser/x"));
        assert!(!on_ipv4_loopback(""));
    }

    #[test]
    fn invalid_pids_are_not_alive() {
        for pid in ["", "invalid", "-1", "0", "4294967295"] {
            assert!(!process_alive(pid), "unexpected live pid: {pid}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn exited_process_is_not_alive() {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id().to_string();
        child.wait().unwrap();
        assert!(!process_alive(&pid));
    }

    #[test]
    fn profiles_have_a_stable_absolute_location() {
        let profile = profile_dir_for("/example/project");
        assert!(profile.is_absolute());
        assert!(profile.starts_with(spectra_home().join("profiles")));
        assert_eq!(profile, profile_dir_for("/example/project"));
        assert_ne!(profile, profile_dir_for("/example/other"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_uses_application_support() {
        if let Some(home) = std::env::var_os("HOME") {
            assert_eq!(spectra_home(), PathBuf::from(home).join("Library/Application Support/Spectra"));
        }
    }
}
