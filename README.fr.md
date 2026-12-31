# Spectra — serveur MCP navigateur natif en Rust

> Version française. English version: [README.md](README.md).

Spectra pilote Chrome directement via le Chrome DevTools Protocol (CDP), sans la couche d'abstraction de Playwright, pour donner à un agent IA (Claude Code ou tout client MCP) un contrôle de navigateur rapide, dense en information, et extensible par projet.

Voir [`docs/COMPARISON.md`](docs/COMPARISON.md) pour le comparatif chiffré face à Playwright MCP, mesuré sur une application réelle, [`docs/BENCH_PLAYWRIGHT.md`](docs/BENCH_PLAYWRIGHT.md) pour 13 parcours reproductibles face à la version de décembre 2026, et [`docs/MAINTENANCE.md`](docs/MAINTENANCE.md) pour reprendre le projet après une pause.

## Pourquoi

- **Binaire Rust natif** : ~27 Mo de RAM pour le process serveur (contre ~130 Mo pour un process Node.js équivalent), pas de runtime à installer.
- **CDP direct** : pas de double hop client → serveur-relais → navigateur.
- **Snapshot condensé** : arbre d'accessibilité élagué (rôles présentationnels retirés) avec des refs courtes `[eN]`, pas de screenshot comme seule source de vérité.
- **Extensible par projet** : chaque dépôt peut définir ses propres scénarios (`.spectra/recipes/*.mjs`) sans jamais recompiler le serveur.
- **Multi-session** : pilote plusieurs Chrome en parallèle (limite configurable), utile pour simuler du multi-utilisateur.
- **Core Web Vitals natifs** : LCP/CLS/FCP/TTFB mesurés via les APIs natives du navigateur (`PerformanceObserver`), sans dépendance externe (pas de Lighthouse, pas de web-vitals.js).
- **Sécurité par construction** : transport stdio uniquement (`rmcp` feature `transport-io`, jamais HTTP/SSE) — aucun socket réseau local n'est jamais ouvert, ce qui élimine structurellement toute la classe de vulnérabilité DNS rebinding qui a touché d'autres serveurs MCP navigateur exposant un transport HTTP local (ex. CVE-2025-9611 sur Playwright MCP). Rien à configurer, rien à auditer sur ce point : le vecteur d'attaque n'existe simplement pas dans cette architecture.

## Installation

### Prérequis

- Rust (édition 2021, toolchain stable). Sur Windows, utiliser la target `x86_64-pc-windows-msvc` ; sur macOS, installer les outils Xcode (`xcode-select --install`).
- Sur Windows : Visual Studio Build Tools avec le workload **Desktop development with C++** (le compilateur MSVC) **et** le composant **Windows SDK — Desktop C++ x64/x86** (contient `kernel32.lib` et les autres bibliothèques Win32 ; souvent absent d'une installation minimale des Build Tools, à ajouter explicitement)
- Node.js **22+** dans le PATH (uniquement nécessaire pour `browser_run_recipe`, dégrade gracieusement si absent) — le runtime des recipes (`recipe-runner.mjs`) utilise le `WebSocket` global natif de Node, stable seulement depuis la version 22 ; sur une version antérieure, `browser_run_recipe` échouerait avec `WebSocket is not defined`
- Google Chrome installé (détecté automatiquement dans les emplacements standards)

### Build

```powershell
cargo build --release
```

Le profil `release` utilise `lto = "thin"` plutôt que `lto = true` (fat LTO) — le LTO complet a fait planter LLVM par manque de mémoire sur une machine de développement standard pendant la mise au point de ce projet ; `thin` capture l'essentiel du gain de performance sans ce risque.

Le binaire final se trouve dans `target/release/spectra-server.exe` sur Windows, ou `target/release/spectra-server` sur macOS/Linux.

### Installation permanente

```powershell
New-Item -ItemType Directory -Force -Path "$env:USERPROFILE\.spectra\bin"
Copy-Item "target\release\spectra-server.exe" "$env:USERPROFILE\.spectra\bin\spectra-server.exe"
```

Sur macOS/Linux :

```sh
mkdir -p "$HOME/.spectra/bin"
cp target/release/spectra-server "$HOME/.spectra/bin/spectra-server"
```

Les profils et le runtime des recipes sont stockés sous `%LOCALAPPDATA%\Spectra` sur Windows,
`~/Library/Application Support/Spectra` sur macOS et `$XDG_DATA_HOME/Spectra`
(par défaut `~/.local/share/Spectra`) sur Linux, jamais dans le dépôt source.

Pour Codex, enregistrer le binaire installé (macOS/Linux) :

```sh
codex mcp add spectra -- "$HOME/.spectra/bin/spectra-server"
```

Node.js 22+ doit être dans le `PATH` du serveur MCP pour les recipes. Avec une
installation Homebrew versionnée de Node, ajouter son répertoire `bin` à cet environnement.

### Conteneur

```bash
docker build -t spectra .
```

```bash
docker run --rm --security-opt seccomp=docker/seccomp-chrome.json spectra doctor
```

Non root, bac à sable de Chrome actif (pas de `--no-sandbox`), aucun port ouvert : le client MCP lui parle par stdio (`docker run -i`). Configuration durcie, volumes et écran virtuel : [`docs/CONTAINER.md`](docs/CONTAINER.md).

## Activation dans Claude Code

Ajoute manuellement l'entrée suivante à ta configuration MCP (`~/.claude.json` ou équivalent selon ta plateforme, section `mcpServers`) :

```json
{
  "mcpServers": {
    "spectra": {
      "command": "%USERPROFILE%\\.spectra\\bin\\spectra-server.exe"
    }
  }
}
```

Une fois ajouté, `/mcp` dans Claude Code doit lister `spectra` avec ses 38 tools disponibles (catalogue plus bas).

## Nettoyage d'urgence

Si des instances Chrome de test s'accumulent (ça arrive si un client MCP crashe sans terminer proprement le serveur) :

```powershell
powershell -File scripts\kill-all-spectra.ps1
```

Ce script cible précisément les process Chrome lancés par Spectra (identifiés par leur `--user-data-dir` sous `%LOCALAPPDATA%\Spectra\profiles`) — il ne touche jamais ton Chrome personnel.

En pratique, ce nettoyage manuel ne devrait presque jamais être nécessaire : chaque démarrage de `spectra-server` balaie automatiquement tous les profils connus et tue tout Chrome dont le PID persisté est vivant mais dont plus aucune session n'est active (orphelin laissé par un hard-kill du dernier serveur qui y était attaché — un `Drop` Rust ne peut par construction jamais s'exécuter sur un process tué de force, donc ce cas ne peut être nettoyé qu'a posteriori, au prochain démarrage).

Alternative depuis Claude Code, sans quitter la conversation :

```
browser_sessions(action="close_all")
```

## Variables d'environnement

| Variable | Rôle |
|---|---|
| `SPECTRA_MAX_SESSIONS` | Nombre maximum de sessions Chrome simultanées (défaut : 6) |
| `SPECTRA_ALLOW_HOSTS` | Hôtes internes autorisés malgré la politique réseau (`localhost:8080,192.168.1.20:*,*.dev.test`). Voir [`docs/SECURITY.md`](docs/SECURITY.md) |
| `SPECTRA_DIALOG_TIMEOUT_S` | Secondes avant qu'un `confirm`/`prompt`/`beforeunload` sans réponse soit refusé (défaut : 120) |
| `SPECTRA_CHROME_PATH` | Chemin explicite vers un binaire Chrome/Chromium, si Spectra ne le trouve pas automatiquement dans les emplacements standards |
| `SPECTRA_MINIMAL_CHROME` | Mettre à `0` pour désactiver les 7 flags de lancement additionnels (GPU, notifications, etc. — voir docs/COMPARISON.md, section V10) qui réduisent l'empreinte RAM de Chrome d'environ 4 %. Actifs par défaut |
| `SPECTRA_WINDOW_SIZE` | Résolution fenêtre + viewport CDP, format `"1920x1080"` (défaut : `1920x1080`, 16:9 dense) |
| `SPECTRA_PREWARM` | Mettre à `1` pour activer le pré-chauffage d'un Chrome dès le démarrage du serveur (TTL 20s si non consommé). Désactivé par défaut — aucun Chrome ne s'ouvre tant qu'un `browser_launch`/`browser_navigate` explicite n'est pas appelé |
| `SPECTRA_HEADLESS` | Mettre à `1` pour ne jamais ouvrir de fenêtre. Sous Linux sans écran, Spectra passe seul en mode sans fenêtre (`headless` dans le résultat de `browser_launch` dit le mode réel) |
| `SPECTRA_TOOLS` | Restreint les outils proposés à l'agent : `core`, des noms, ou des retraits (`-browser_evaluate`). Tous par défaut |
| `SPECTRA_ACTION_WAIT_MS` | Attente maximale des requêtes déclenchées par une action (4000) |
| `SPECTRA_FRAMES` | Mettre à `all` pour lire et remplir les iframes d'un autre site (paiement, widget). Coupe l'isolation des sites de Chrome : sites de confiance seulement, voir [`docs/SECURITY.md`](docs/SECURITY.md). Désactivé par défaut |
| `SPECTRA_NO_SANDBOX` | Mettre à `1` pour couper le bac à sable de Chrome là où l'hôte ne le permet pas. Pages de confiance seulement, voir [`docs/CONTAINER.md`](docs/CONTAINER.md) |
| `SPECTRA_BOT_AUTH_AGENT` | Origine https qui publie la clé publique de l'agent : les navigations sont alors signées (Web Bot Auth). Désactivé par défaut. Voir [`docs/IDENTITY.md`](docs/IDENTITY.md), aussi pour les autres `SPECTRA_BOT_AUTH_*` |
| `SPECTRA_STEALTH` | Mettre à `1` pour désactiver les signaux de détection d'automatisation les plus visibles côté page (`navigator.webdriver`, bannière "Chrome est contrôlé", GPU désactivé) — pour piloter un site tiers qui bloque les navigateurs automatisés détectés. Désactivé par défaut (`SPECTRA_MINIMAL_CHROME` reste le mode normal, optimisé perf plutôt que discrétion). Combiner avec `ctx.addInitScript()` côté recipe pour un script d'évasion JS plus poussé (masquer `navigator.plugins`, WebGL fingerprint, etc.) |
| `SPECTRA_USER_AGENT` | User-agent custom (utile en mode stealth — un user-agent par défaut contenant `HeadlessChrome` est lui-même un signal de détection), sans effet si `SPECTRA_STEALTH` n'est pas activé |

## Catalogue des tools

38 outils, tous préfixés `browser_`. La liste exacte est celle de `tools/list` (les `#[tool(...)]` de `crates/spectra-tools/src/server.rs`) ; `tests/smoke.mjs` échoue si elle diffère de celle qu'il déclare. Tous les outils agissant sur une page acceptent `project` (clé de projet) et `session=<id>` (session d'agent, voir « Plusieurs agents en parallèle »). Formats JSON stables : [`docs/FORMATS.md`](docs/FORMATS.md).

| Tool | Description |
|---|---|
| `browser_launch` | Démarre ou rattache Chrome pour le projet courant |
| `browser_snapshot` | Capture l'arbre d'accessibilité condensé (texte + refs `[eN]`, avec état `[disabled]`/`[checked]`/`[expanded]`/... quand présent). Avec `diff_only=true`, ne retourne qu'un résumé compact des nœuds ajoutés/retirés/modifiés depuis le précédent snapshot de cette page (diff structurel par `backendDOMNodeId`, pas par texte de ligne). Avec `check_a11y=true`, ajoute une liste `a11y_issues` de problèmes d'accessibilité basiques détectés. Avec `detail="compact"` ou `"refs_only"`, réduit la verbosité pour économiser des tokens (voir `docs/COMPARISON.md`, section V8) |
| `browser_navigate` | Navigue vers une URL, attend le montage applicatif |
| `browser_click` | Clique sur une ref ou un libellé exact (`Valider`, `Ligne 3 > Supprimer`). Attend les requêtes déclenchées, puis renvoie le changement, les requêtes en échec, les exceptions et les onglets ouverts ([`docs/ACTIONS.md`](docs/ACTIONS.md)). Supporte `diff_only=true` |
| `browser_type` | Saisit du texte, option de soumission (Entrée). Supporte `diff_only=true` |
| `browser_fill_form` | Remplit plusieurs champs en un seul appel. Supporte `diff_only=true` |
| `browser_select_option` | Sélectionne une option de `<select>`. Supporte `diff_only=true` |
| `browser_hover` | Survole un élément. Supporte `diff_only=true` |
| `browser_screenshot` | Capture image (réservé aux vérifications visuelles) |
| `browser_wait_for` | Attend qu'un texte soit affiché et/ou qu'une ref désigne un élément réellement rendu (`DOM.getBoxModel` valide), avec timeout configurable |
| `browser_console_messages` | Messages console dédupliqués, avec compteur |
| `browser_network_requests` | Requêtes réseau groupées par domaine/statut |
| `browser_network_request_detail` | Détail complet d'une requête (headers, statut) |
| `browser_evaluate` | Exécute une expression JavaScript dans la page |
| `browser_find` | Cherche dans toute la page (texte, rôle : « bouton enregistrer », « champ email ») : ≤ 8 lignes `[ref rôle nom]`. Le moins cher pour cibler un élément |
| `browser_read` | Texte lisible du contenu principal (articles, docs, tableaux), paginé (`offset`) |
| `browser_press` | Appuie une touche ou une combinaison (`Enter`, `Escape`, `Control+a`…), avec focus optionnel sur une ref |
| `browser_scroll` | Fait défiler (`down`/`up`/`top`/`bottom`) ou amène une ref dans la vue |
| `browser_context` | Mode copilote : sélection, champ actif, dernier clic de l'utilisateur, onglets |
| `browser_audit` | Audit accessibilité (note /100, défauts avec refs) et performance (LCP, CLS, poids, DOM) — remplace l'ancien `browser_performance_metrics` |
| `browser_source` | D'où vient cet élément : `fichier:ligne` (React dev), composants, code correspondant selon Cortex |
| `browser_visual` | Régression visuelle : `baseline`, `compare`, `accept`, `list` |
| `browser_budget` | Jauge de coût en jetons : `status`, `set`, `reset`, `off` |
| `browser_tabs` | Liste/ouvre/ferme/sélectionne un onglet, `clean` ferme les autres |
| `browser_file_upload` | Upload de fichiers vers un `<input type=file>` |
| `browser_run_recipe` | Exécute une recipe `.mjs` du projet courant |
| `browser_recipe` | Parcours rejouables sans jetons (`.spectra/recipes/<nom>.json`) : `record`, `stop`, `run`, `list`, `show`, `delete`, `expect`, `expect_not` |
| `browser_suite` | Rejoue plusieurs recettes en parallèle (onglets d'un même Chrome), avec `setup` (connexion), isolation optionnelle |
| `browser_prove` | Rejoue une recette et écrit un dossier de preuves (`proof.json`, captures avant/après, erreurs console, requêtes en échec). Format `spectra.proof/1` |
| `browser_hmr` | Attend le rechargement à chaud (Vite, webpack) après une édition : `update`, `full-reload`, `error`, `timeout`, `no-hmr`. Format `spectra.hmr/1` |
| `browser_design_review` | Revue de design d'après un profil de style JSON : largeurs, clair/sombre, contrôles mesurables, constats par gravité. Format `spectra.design-review/1` (voir [`docs/DESIGN_REVIEW.md`](docs/DESIGN_REVIEW.md)) |
| `browser_render` | Rend une URL avec JavaScript dans un contexte isolé (réseau interne refusé) : HTML final, texte, réponses JSON, écrits dans un fichier. Format `spectra.render/1` ([`docs/RENDER.md`](docs/RENDER.md)) |
| `browser_dialog` | Dialogue JavaScript en attente (`confirm`, `prompt`, `beforeunload`) : `status`, `accept`, `dismiss` (+ `text`). Jamais accepté d'office |
| `browser_sessions` | `list`, `end` (ferme TA session d'agent), `close` (un projet), `close_all`, `gc` |
| `browser_report` | Compile le journal de la session (navigations, actions, erreurs, dialogs) en un rapport structuré |
| `browser_act_sequence` | Exécute une séquence d'actions (`click`/`type`/`select_option`/`hover`/`press`/`wait`) en un seul appel, sans repasser par un tour de raisonnement entre chaque étape. Un libellé peut viser un élément qui n'apparaît qu'après l'étape précédente. Avec `diff_only=true`, ajoute un résumé compact du changement (capturé une fois, après la dernière étape) |
| `browser_storage_state` | Exporte (`action="export"`) ou réinjecte (`action="import"`) cookies + localStorage + sessionStorage de la page active — évite de rejouer un flow de login complet à chaque nouvelle session de test sur une appli authentifiée |
| `browser_drag` | Glisse un élément (`from_ref`) vers un autre (`to_ref`) — réordonner une liste, déplacer une carte kanban. Mouvement de souris progressif (pas un téléportement) pour armer les capteurs de pointeur des librairies DnD JS (dnd-kit, react-dnd, sortablejs) |

## Extensibilité par projet

Crée `<ton-projet>/.spectra/recipes/<nom>.mjs` :

```js
export default async function loginAdmin(ctx, args) {
  await ctx.navigate(`${process.env.SPECTRA_BASE_URL}/login`);
  const snap = await ctx.snapshot();

  const emailRef = ctx.findRef(snap, { role: "textbox", name: /email/i });
  await ctx.type(emailRef, args.email);

  const pwRef = ctx.findRef(snap, { role: "textbox", name: /mot de passe|password/i });
  await ctx.type(pwRef, args.password, { submit: true });

  await ctx.waitFor({ text: "Tableau de bord", timeoutMs: 8000 });
  return { loggedIn: true };
}
```

Appel depuis Claude Code :

```
browser_run_recipe(project="mon-projet", recipe="login_admin", args={email: "test@exemple.fr", password: "..."})
```

Le runtime Node (`recipe-runner.mjs`, un client CDP minimal sans dépendance npm) est embarqué dans le binaire et auto-installé dans `%LOCALAPPDATA%\Spectra\runtime\` au premier appel — rien à installer manuellement.

Secrets : passe-les explicitement dans `args` de `browser_run_recipe` (pas de mécanisme `.env`/`.gitignore` automatique pour l'instant).

## Gestion multi-session

Par défaut, jusqu'à **6 sessions Chrome simultanées** (configurable via `SPECTRA_MAX_SESSIONS`), une par clé de projet. Un second `browser_launch` sur le même projet réutilise toujours la session existante plutôt que d'en spawn une nouvelle.

Utile pour piloter plusieurs navigateurs en parallèle — par exemple simuler plusieurs utilisateurs testant une édition collaborative sur une même application.

### Plusieurs agents en parallèle : `session=<id>`

Pour que plusieurs agents partagent un même Chrome sans se marcher dessus, chacun choisit un identifiant de session (`session=<id>`), le donne à `browser_launch` puis le repasse sur **chaque** outil. L'agent n'atteint alors que SES onglets ; la session principale n'atteint jamais ceux d'un agent ; ni `clean` ni le plafond d'onglets ne ferment un onglet de l'utilisateur. Il termine par `browser_sessions action=end`. Sans `session`, rien ne change : session principale, projet par défaut.

```
browser_launch(session="agent-a", headless=true)            # onglets à agent-a seul
browser_launch(session="agent-b", isolated=true)            # + cookies et stockage séparés
browser_navigate(session="agent-a", url="...")  →  browser_click(session="agent-a", ref="...")
browser_navigate(session="agent-b", url="...")  →  browser_snapshot(session="agent-b")
browser_sessions(action="end", session="agent-a")           # ferme ses onglets, libère sa mémoire
```

Options de `browser_launch` avec `session` : `isolated` (contexte de navigation séparé) et `owner_pid` (la disparition de ce process ferme la session). Un ramasse-miettes referme aussi les sessions inactives et les onglets d'un process disparu (`browser_sessions action=gc` le force). `project` reste la clé du Chrome (et le dossier `.spectra/` des recettes, preuves et références visuelles) : il sert à viser un autre projet, pas à partager un Chrome entre agents. Tests : `tests/agents.mjs`.

## Authentification persistante

Sur une appli authentifiée, refaire un flow de login complet (snapshot + type × 2 + click + wait_for) à chaque nouvelle session de test coûte cher en tools/tokens. `browser_storage_state` capture cookies + localStorage + sessionStorage une fois après un login réussi, réinjectables ensuite dans n'importe quelle session future :

```
# une fois, après un login manuel/scripté réussi
state = browser_storage_state(action="export")

# dans une future session (même navigateur ou non) :
browser_navigate(url="https://mon-appli.exemple.fr/")   # d'abord naviguer vers l'origine cible
browser_storage_state(action="import", state=state)     # cookies + localStorage + sessionStorage restaurés
browser_navigate(url="https://mon-appli.exemple.fr/dashboard")  # déjà authentifié
```

localStorage/sessionStorage sont intrinsèquement scopés à l'origine du navigateur — `import` doit être appelé APRÈS avoir navigué vers l'origine cible, sinon ils se posent sur la mauvaise origine (mêmes contraintes que `storageState` de Playwright). Les cookies, eux, n'ont pas cette contrainte (scopés explicitement via `domain`/`path`).

## Dialogs JS (alert/confirm/prompt)

Un `alert()` (un seul bouton, sans effet) est fermé aussitôt et journalisé. Un `confirm()`, `prompt()` ou `beforeunload` n'est **jamais accepté d'office** : il reste en attente, les outils qui agissent sur la page s'arrêtent avec une erreur qui décrit la question, et l'agent décide avec `browser_dialog` (`action=accept` ou `dismiss`, `text` pour un prompt). Sans réponse sous `SPECTRA_DIALOG_TIMEOUT_S` secondes (défaut 120), la question est refusée. Tout dialogue reste visible a posteriori via `browser_dialog action=status` et `browser_report` (`summary.dialogs`).

## Sécurité

Pages visitées = données non fiables. Par défaut, le réseau interne (localhost, 10/8, 172.16/12, 192.168/16, 169.254/16, `file:`, schémas exotiques) est refusé pour la navigation, les onglets, les recettes et `browser_render`, redirections et iframes comprises. Seul le propriétaire peut déroger, par configuration : `SPECTRA_ALLOW_HOSTS=localhost:8080,127.0.0.1:*` (jamais par un paramètre d'outil). Détail, limites connues, noms de recettes assainis : [`docs/SECURITY.md`](docs/SECURITY.md).

## Pré-chauffage au démarrage

Avec `SPECTRA_PREWARM=1`, dès le lancement du serveur, Spectra pré-chauffe silencieusement un Chrome pour le répertoire courant (le projet le plus probable) sans bloquer le handshake MCP. Si le premier `browser_launch`/`browser_navigate` cible ce même projet, il récupère instantanément ce Chrome déjà démarré. S'il n'est jamais consommé, il se ferme automatiquement après 20 secondes — aucun risque d'accumulation silencieuse.

## Tests

```
node tests/smoke.mjs      # les 38 outils, un par un
node tests/security.mjs   # politique réseau, dialogues JS, noms de recettes, piles console
node tests/agents.mjs     # sessions d'agent : isolation, fermeture, ramasse-miettes, parallélisme (--no-measure saute la mesure)
```

Tests de bout en bout : protocole MCP stdio réel (pas de mock), vrai Chrome sans fenêtre, pages servies en http local. Ils ne compilent rien : construis d'abord le binaire (`cargo build --release -p spectra-server`). Le binaire par défaut est `target/release/spectra-server(.exe)` ; `SPECTRA_EXE=chemin/vers/spectra-server.exe` en cible un autre, `SPECTRA_TEST_VERBOSE=1` affiche les logs du serveur. Le client MCP partagé est `tests/lib/mcp.mjs`. Les serveurs de test autorisent leur page locale par `SPECTRA_ALLOW_HOSTS` (sinon la politique réseau la refuse).

`tests/smoke.mjs` commence par un **test de couverture** : la liste `tools/list` du serveur doit être exactement l'ensemble des outils que le fichier déclare couverts (ou exclus, avec la raison écrite). Ajouter ou retirer un outil sans mettre à jour ce fichier fait échouer la suite, et chaque outil déclaré doit avoir été appelé avec une assertion sur le résultat réel.

Les refs `[eN]` sont stables (valables tant que l'élément existe), mais les tests cherchent la ref avec `browser_find` juste avant de s'en servir : un test ne dépend pas de cette garantie.

## Architecture

```
crates/
├── spectra-cdp/       # Client CDP (launcher, session, snapshot, actions, observers réseau/console)
├── spectra-tools/      # Tools MCP exposés (schémas, routage rmcp)
└── spectra-server/     # Binaire, transport stdio MCP
runtime/
└── recipe-runner.mjs  # Client CDP JS minimal (embarqué dans le binaire via include_str!, auto-installé)
scripts/
└── kill-all-spectra.ps1  # Nettoyage d'urgence des Chrome de test
```

Bibliothèques principales : `chromiumoxide` (client CDP), `rmcp` (SDK MCP officiel Rust), `tokio` (runtime async).

## Historique du développement et limitations connues

Voir [`docs/COMPARISON.md`](docs/COMPARISON.md) — comparatif chiffré face à Playwright MCP et récit honnête de chaque vague de développement (V1 à aujourd'hui), y compris les tentatives abandonnées et les bugs trouvés en testant activement contre une application réelle.

## Licence

Gratuit à utiliser, y compris commercialement. Interdit de l'utiliser pour construire un produit ou service concurrent. Contributions bienvenues. Voir [LICENSE](LICENSE) (PolyForm Shield 1.0.0). Source-available, pas open source.
