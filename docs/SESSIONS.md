# Sessions d'agent : plusieurs agents, un Chrome, aucun marche-pied

Plusieurs agents (ou sous-agents) peuvent piloter Chrome EN MÊME TEMPS sans se marcher dessus. Chaque agent a
un identifiant de **session** ; ses onglets sont à lui seul.

## Contrat

| Étape | Appel |
|---|---|
| Début | `browser_launch session="<id>" [isolated=true] [owner_pid=<pid>] [project="<dossier>"]` |
| Pendant | `session="<id>"` sur **chaque** outil (le défaut global du serveur n'est jamais modifié par un appel avec `session`) |
| Fin (explicite) | `browser_sessions action="end" session="<id>"` → `{ "ended", "tabs_closed", "tracked" }` |

- `<id>` : 1 à 64 caractères parmi lettres, chiffres, `-`, `_`, `.`, `:` (ex. `sub-agent-7f3a`).
- `project` : dossier du projet (défaut : celui du serveur). Une session est liée à UN projet, donc à un Chrome ;
  plusieurs sessions du même projet partagent ce Chrome.
- `isolated=true` : un contexte de navigation à lui (cookies, `localStorage`, sessions séparés de tout autre agent).
  Sans, les onglets de l'agent partagent le profil du projet (même connexion), mais restent à lui.
- `owner_pid` : pid du process de l'agent. S'il disparaît, la session est fermée d'office.

## Ce qui est garanti

- Un agent ne voit (`browser_tabs`), ne cible (`page_id`), ne ferme et ne nettoie QUE ses onglets ; viser l'onglet
  d'un autre est une erreur explicite. La session principale (sans `session`) n'atteint jamais les onglets d'un agent.
- Il n'existe plus de « dernier onglet sélectionné » partagé : chaque session a son onglet actif.
- `end` ferme les onglets, dispose le contexte isolé et libère les registres par page (journaux console/réseau, refs,
  dernier rendu, dialogues, HMR) ; `browser_sessions action=list` expose `tracked` (compteurs par registre) pour le vérifier.
- Jamais fermés d'office : la session principale, les onglets ouverts par l'utilisateur (Spectra ne ferme que les
  onglets qu'il a lui-même ouverts, y compris pour `clean` et le plafond d'onglets `SPECTRA_MAX_TABS`).

## Ramasse-miettes (efficience)

Une tâche de fond (toutes les `SPECTRA_GC_INTERVAL_S` secondes, défaut 30) ferme :
- les sessions d'agent inactives depuis `SPECTRA_AGENT_IDLE_MIN` minutes (défaut **10** ; décimales permises ; `0` = jamais) ;
- les sessions dont `owner_pid` n'existe plus ;
- les onglets ouverts par Spectra pour un process aujourd'hui disparu (agent planté ou tué : un autre serveur
  attaché au même Chrome les ramasse).
`browser_sessions action=gc` lance une passe tout de suite et rend `{ agents_closed, orphan_tabs_closed }`.

## Pour le mod « ateliers » (attribution d'un identifiant par sous-agent)

1. À la création d'un sous-agent : choisir `session = "<nom-du-sous-agent>-<court-hasard>"`.
2. Le dire au sous-agent (ou passer `session` dans son MCP) pour qu'il le repasse sur chaque outil Spectra.
3. À la fin du sous-agent (succès, erreur, arrêt) : appeler **`browser_sessions`** avec
   `{ "action": "end", "session": "<id>" }` (idempotent côté erreur : « session inconnue » veut dire déjà fermée).
4. Filet : donner `owner_pid` (pid du process du sous-agent) à `browser_launch` ; le ramasse-miettes ferme tout seul
   si l'appel de fin n'a jamais lieu.

## Mesures (tests/agents.mjs, section D ; Chrome sans fenêtre, 1 parcours = ouvrir, saisir, valider, lire, capturer)

| Agents en parallèle | Process séparés (un serveur chacun) | Sessions dans un seul serveur |
|---|---|---|
| 1 | 3,85 s | — |
| 2 | 4,13 s | 4,02 s |
| 4 | 4,76 s | 4,20 s |

Chaque parcours voit SA page ; 4 agents coûtent environ +24 % de temps mural par rapport à 1 (et non ×4).
