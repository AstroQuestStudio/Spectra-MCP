# Formats JSON stables de Spectra

Chaque format porte un champ `"schema": "spectra.<nom>/<version>"`. Un champ ajouté ne change pas la
version ; un champ retiré ou renommé l'incrémente. Les champs optionnels absents sont OMIS (jamais `null`
sauf mention). Les horodatages `*_ts` sont en millisecondes depuis l'époque Unix.

## `spectra.console/1` — `browser_console_messages`

```json
{
  "schema": "spectra.console/1",
  "page": { "url": "http://localhost:8080/app" },
  "messages": [
    {
      "level": "error",                // error | warning | log
      "kind": "exception",             // console | exception | unhandledrejection
      "text": "TypeError: Cannot read properties of undefined (reading 'id')",
      "count": 2,                      // occurrences identiques regroupées
      "first_ts": 1763660000000, "last_ts": 1763660000500,
      "location": "http://localhost:8080/src/App.tsx?t=17636:42:17",   // cadre le plus haut, absent si inconnu
      "stack": [                       // du plus récent au plus ancien, 15 cadres au plus, absent si inconnue
        { "function": "render", "url": "http://localhost:8080/src/App.tsx?t=17636", "line": 42, "column": 17 }
      ]
    }
  ]
}
```

- `line` et `column` sont à **base 1** (comme les outils de développement). Pour la bibliothèque `source-map`
  de Mozilla (ligne base 1, colonne base 0) : `column - 1`.
- `url` est celle que Chrome a vue, sans transformation. Avec Vite en développement elle porte souvent
  `?t=<horodatage>` ; le fichier source s'obtient en retirant la requête puis en suivant la carte source
  (`//# sourceMappingURL`). C'est ce que `cortex trace` fait.
- `text` ne contient ni la pile ni l'emplacement (déjà dans `stack`) ; 2 000 caractères au plus.
- `kind=unhandledrejection` : promesse rejetée non gérée (`Uncaught (in promise) …`).
- La déduplication se fait sur (niveau, texte) ; la pile gardée est celle de la première occurrence.

## `spectra.proof/1` — `browser_prove` (fichier `proof.json`)

Dossier : `<projet>/.spectra/proofs/<étiquette>/` avec `proof.json`, `00-start.jpg`, `NN-after.jpg`. Les chemins
de captures sont **relatifs** à `dir`.

```json
{
  "schema": "spectra.proof/1",
  "recipe": "login", "project": "C:/Users/me/app",
  "dir": "C:/Users/me/app/.spectra/proofs/login-1763660000000",
  "started_ms": 1763660000000, "duration_ms": 4210,
  "result": "pass",                       // pass | fail
  "steps_total": 6, "steps_done": 6,
  "failed_step": 3, "failure": "cliquer « Valider » : cible introuvable",   // seulement si fail
  "steps": [
    { "index": 0, "op": "nav", "desc": "…", "ok": true, "ms": 820,
      "before": "00-start.jpg", "after": "01-after.jpg", "url_after": "http://localhost:8080/login" },
    { "index": 1, "op": "click", "desc": "…", "ok": false, "error": "cible introuvable",
      "before": "01-after.jpg", "after": "02-after.jpg", "ms": 1900 }
  ],
  "console_errors":   [ /* entrées spectra.console/1 de niveau error, avec piles */ ],
  "failed_requests":  [ { "request_id": "…", "url": "…", "method": "POST", "status": 500 },
                        { "request_id": "…", "url": "…", "method": "GET", "failure": "net::ERR_CONNECTION_REFUSED" } ],
  "blocked_requests": [ { "url": "http://169.254.169.254/", "reason": "…", "ts": 1763660000100 } ],
  "dialogs":          [ { "kind": "confirm", "message": "Supprimer ?", "resolution": "dismissed_timeout", "ts": 1763660001000 } ],
  "final_screenshot": "06-after.jpg",
  "report": "C:/Users/me/app/.spectra/proofs/login-1763660000000/proof.json"
}
```

- « Avant » de l'étape N = « après » de l'étape N-1 (même fichier) ; pour l'étape 0, `00-start.jpg`.
- `ok:true, skipped:true` : étape facultative dont la cible était absente.
- `healed` (texte) : cible réparée automatiquement (libellé voisin).
- La réponse de l'outil MCP est un résumé court (`result`, `steps`, compteurs, `dir`, `report`) : le détail est dans le fichier.

## `spectra.hmr/1` — `browser_hmr`

```json
{
  "schema": "spectra.hmr/1",
  "result": "update",                     // update | full-reload | error | timeout | no-hmr
  "waited_ms": 312,
  "events": [ { "ts": 1763660000000, "kind": "update", "paths": ["/src/App.tsx"] } ],
  "console_errors": [ { "text": "…", "location": "…:12:3", "kind": "exception" } ]
}
```

- `error` : erreur de compilation annoncée par le serveur de développement ; `events[].message` et
  `events[].location` (`fichier:ligne:colonne`) la décrivent.
- `timeout` : la page a un HMR mais rien n'est arrivé ; `no-hmr` : aucune trame HMR vue sur cette page.
- Une trame arrivée AVANT l'appel (édition immédiatement suivie de l'appel) est rendue, une seule fois.
- `console_errors` : erreurs console apparues depuis l'événement (5 au plus).

## `spectra.dialog/1` — `browser_dialog`

```json
{ "schema": "spectra.dialog/1",
  "pending": { "kind": "confirm", "message": "Supprimer ?", "url": "…", "ts": 1763660000000 },
  "history": [ { "kind": "alert", "message": "…", "resolution": "accepted_auto", "ts": 1763660000000 } ] }
```

`resolution` : `accepted_auto` (alert uniquement) · `accepted` · `dismissed` · `dismissed_timeout` · `closed_by_page`.

## `spectra.render/1` — `browser_render`, `spectra-server capture`

Voir `RENDER.md`.

## `spectra.design-review/1` — `browser_design_review`

Voir `DESIGN_REVIEW.md`.

## Sessions d'agent — `browser_sessions action=list`

```json
{ "active_sessions": [ { "project": "C:/app", "port": 9250,
                         "agents": [ { "session": "agent-1", "tabs": 1, "isolated": true, "idle_s": 12 } ] } ],
  "max_sessions": 6,
  "tracked": { "observers": 3, "refs": 3, "snapshots": 3, "dialogs": 3, "hmr": 3 } }
```

`tracked` compte les registres par page : il doit revenir à zéro quand les onglets sont fermés (preuve de
non-fuite). `browser_sessions action=end session=<id>` rend `{ "ended", "tabs_closed", "tracked" }`.

## `spectra.doctor/1` — `spectra-server doctor`

`ok`, `version`, `platform`, `data_dir { path, writable }`, `chrome { product, headless, ready_ms, seen_by_sites { user_agent,
webdriver } }` (ou `chrome { error }`), `sandbox`, `node`, `identity { configured, agent, keyid | error }`. `node` vaut `null` si Node
est absent. Code de sortie : 0 si `ok`.
