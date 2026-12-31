//! Processus du système : vivant ? est-ce bien celui qu'on croit ? comment l'arrêter ?
//!
//! Un PID seul ne prouve rien : il est réutilisé, et dans un conteneur il repart de 1 à chaque
//! démarrage alors que le profil (volume) garde l'ancien. Tuer « le PID noté dans chrome.pid » sans
//! vérifier QUI le porte reviendrait à tuer un innocent : tout arrêt passe donc par un contrôle d'identité.

use std::path::Path;

/// Un process porte-t-il ce PID ? Un zombie (terminé, pas encore récolté) compte comme mort.
pub fn alive(pid: u32) -> bool {
    // 0 désigne un groupe et tout ce qui dépasse i32 devient négatif pour kill(2) : jamais un vrai PID
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    imp::alive(pid)
}

/// PID d'un AUTRE spectra-server vivant (ou le nôtre). Sous Linux, un PID réutilisé par un programme
/// quelconque est écarté ; ailleurs, seule l'existence est vérifiée.
pub fn is_live_spectra(pid: u32) -> bool {
    alive(pid) && imp::same_program(pid)
}

/// Ce PID est-il un Chrome lancé sur CE profil ? (ligne de commande : `--user-data-dir=<profil>`)
pub fn is_chrome_of(pid: u32, profile_dir: &Path) -> bool {
    imp::reap(pid);
    alive(pid) && imp::is_chrome_of(pid, profile_dir)
}

/// Arrête le Chrome de ce profil et tout son arbre. Sans effet si le PID n'est plus ce Chrome.
pub fn kill_chrome_of(pid: u32, profile_dir: &Path) {
    if is_chrome_of(pid, profile_dir) {
        imp::kill_tree(pid);
    }
}

/// La ligne de commande contient-elle exactement `--user-data-dir=<profil>` (et pas un préfixe) ?
#[cfg(any(unix, test))]
fn mentions_profile(cmdline: &str, profile_dir: &Path) -> bool {
    let needle = format!("--user-data-dir={}", profile_dir.display());
    cmdline.match_indices(&needle).any(|(i, _)| {
        let rest = &cmdline[i + needle.len()..];
        rest.is_empty() || rest.starts_with(['\0', ' ', '\n'])
    })
}

/// Descendants de `root` d'après des couples (pid, parent), `root` exclu.
#[cfg(any(unix, test))]
fn descendants(root: u32, table: &[(u32, u32)]) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    let mut frontier = vec![root];
    while let Some(p) = frontier.pop() {
        for (pid, parent) in table {
            if *parent == p && *pid != root && !out.contains(pid) {
                out.push(*pid);
                frontier.push(*pid);
            }
        }
    }
    out
}

#[cfg(unix)]
mod imp {
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Récolte notre enfant s'il est terminé : le `Child` de Chrome est oublié volontairement
    /// (launcher.rs), personne d'autre ne le fait. Sans effet si ce n'est pas notre enfant.
    pub fn reap(pid: u32) {
        let mut status = 0;
        // SAFETY : WNOHANG, pointeur valide ; ECHILD si le PID n'est pas à nous.
        unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
    }

    pub fn alive(pid: u32) -> bool {
        // SAFETY : signal 0 = simple test d'existence, aucun signal n'est envoyé.
        let found = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        found && !is_zombie(pid)
    }

    fn signal(pid: u32, sig: libc::c_int) {
        // SAFETY : pid validé par l'appelant (non nul, tient dans un i32).
        unsafe { libc::kill(pid as libc::pid_t, sig) };
    }

    pub fn is_chrome_of(pid: u32, profile_dir: &Path) -> bool {
        command_line(pid).is_some_and(|c| super::mentions_profile(&c, profile_dir))
    }

    /// Arrêt propre d'abord (Chrome écrit ses cookies sur disque), puis forcé pour ce qui reste.
    pub fn kill_tree(root: u32) {
        let mut tree = super::descendants(root, &process_table());
        tree.push(root);
        signal(root, libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            reap(root);
            tree.retain(|p| alive(*p));
            if tree.is_empty() {
                return;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        for p in &tree {
            signal(*p, libc::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(50));
        reap(root);
    }

    #[cfg(target_os = "linux")]
    mod sys {
        /// (état, parent) depuis /proc/<pid>/stat ; le nom entre parenthèses peut contenir des espaces.
        fn stat(pid: u32) -> Option<(char, u32)> {
            let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let mut f = s[s.rfind(')')? + 1..].split_whitespace();
            Some((f.next()?.chars().next()?, f.next()?.parse().ok()?))
        }

        pub fn is_zombie(pid: u32) -> bool {
            matches!(stat(pid), Some(('Z' | 'X', _)))
        }

        pub fn command_line(pid: u32) -> Option<String> {
            std::fs::read(format!("/proc/{pid}/cmdline")).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
        }

        pub fn process_table() -> Vec<(u32, u32)> {
            let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
            dir.flatten()
                .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
                .filter_map(|pid| stat(pid).map(|(_, parent)| (pid, parent)))
                .collect()
        }

        pub fn same_program(pid: u32) -> bool {
            let comm = |p: String| std::fs::read_to_string(format!("/proc/{p}/comm")).ok();
            match (comm(pid.to_string()), comm("self".into())) {
                (Some(a), Some(b)) => a == b,
                // illisible : on ne conclut pas « mort » sur une absence de preuve
                _ => true,
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    mod sys {
        fn ps(args: &[&str]) -> Option<String> {
            let out = std::process::Command::new("/bin/ps").args(args).output().ok()?;
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        }

        pub fn is_zombie(pid: u32) -> bool {
            ps(&["-o", "stat=", "-p", &pid.to_string()]).is_some_and(|s| s.trim_start().starts_with('Z'))
        }

        pub fn command_line(pid: u32) -> Option<String> {
            ps(&["-ww", "-o", "command=", "-p", &pid.to_string()])
        }

        pub fn process_table() -> Vec<(u32, u32)> {
            ps(&["-axo", "pid=,ppid="])
                .unwrap_or_default()
                .lines()
                .filter_map(|l| {
                    let mut f = l.split_whitespace();
                    Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
                })
                .collect()
        }

        pub fn same_program(_pid: u32) -> bool {
            true
        }
    }

    pub use sys::same_program;
    use sys::{command_line, is_zombie, process_table};
}

/// Windows : comportement historique (tasklist / taskkill), inchangé.
#[cfg(windows)]
mod imp {
    use std::path::Path;

    pub fn reap(_pid: u32) {}

    pub fn alive(pid: u32) -> bool {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }

    pub fn same_program(_pid: u32) -> bool {
        true
    }

    pub fn is_chrome_of(_pid: u32, _profile_dir: &Path) -> bool {
        true
    }

    pub fn kill_tree(pid: u32) {
        let _ = std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).output();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_pids_are_never_alive() {
        for pid in [0, i32::MAX as u32 + 1, u32::MAX] {
            assert!(!alive(pid), "{pid}");
        }
        assert!(alive(std::process::id()));
        assert!(is_live_spectra(std::process::id()));
    }

    #[test]
    fn profile_match_is_exact() {
        let p = Path::new("/data/Spectra/profiles/abc");
        assert!(mentions_profile("chrome\0--user-data-dir=/data/Spectra/profiles/abc\0--x", p));
        assert!(mentions_profile("chrome --user-data-dir=/data/Spectra/profiles/abc", p));
        assert!(!mentions_profile("chrome\0--user-data-dir=/data/Spectra/profiles/abcdef\0", p));
        assert!(!mentions_profile("sleep\060", p));
    }

    #[test]
    fn descendants_follow_the_whole_tree() {
        let mut d = descendants(10, &[(10, 1), (11, 10), (12, 11), (13, 1), (14, 12)]);
        d.sort();
        assert_eq!(d, [11, 12, 14]);
    }

    #[cfg(unix)]
    #[test]
    fn a_zombie_is_dead() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!alive(child.id()));
        let _ = child.wait();
    }

    /// Le cas du conteneur : `chrome.pid` périmé, PID repris par un programme sans rapport.
    #[cfg(unix)]
    #[test]
    fn a_recycled_pid_is_never_killed() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        kill_chrome_of(child.id(), Path::new("/data/Spectra/profiles/abc"));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(child.try_wait().unwrap().is_none(), "un innocent a été tué");
        child.kill().unwrap();
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn the_chrome_of_this_profile_is_killed_with_its_children() {
        let dir = std::env::temp_dir().join(format!("spectra-kill-{}", std::process::id()));
        let script = "sleep 31 & echo $!; wait";
        let mut child = std::process::Command::new("sh")
            .args(["-c", script, "chrome", &format!("--user-data-dir={}", dir.display())])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut line).unwrap();
        let grandchild: u32 = line.trim().parse().unwrap();
        assert!(alive(grandchild));
        kill_chrome_of(child.id(), &dir);
        assert!(!alive(child.id()));
        assert!(!alive(grandchild), "le petit-enfant a survécu");
    }
}
