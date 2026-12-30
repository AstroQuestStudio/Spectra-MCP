# Rendu JavaScript d'une URL (pour Cortex Web, option B)

Besoin (Cortex `docs/WEB.md` §6 et §8) : « rends cette URL et donne-moi le HTML final », sous les mêmes
protections réseau que le reste de Spectra, sans tour de modèle par page.

## Appel en ligne de commande (sans MCP)

```
spectra-server capture <url> [--timeout S] [--json-responses] [--project DIR] [--session ID] [--out FICHIER]
```

- Chrome sans fenêtre, **contexte de navigation isolé** (aucun cookie de l'utilisateur), page fermée ensuite ;
  la session `capture-<pid>` (ou `--session`) est fermée à la fin.
- Sortie : un seul objet JSON `spectra.render/1` sur stdout (ou dans `--out`).
- Code de sortie : `0` rendu · `1` erreur (délai, Chrome absent…) · `2` usage · `3` **refusé par la politique réseau**
  (le JSON porte alors `{"error": "…", "refused": true}`).
- Plusieurs appels en parallèle : un `--session` distinct chacun (le défaut `capture-<pid>` l'est déjà).
- Un appel démarre et ferme un Chrome (≈ 1 à 2 s) ; pour un lot, utiliser l'outil MCP `browser_render`
  (Chrome gardé) ou lancer les appels en parallèle sous un même `--project` (Chrome partagé tant qu'un appel
  est actif).

## Format `spectra.render/1`

```json
{
  "schema": "spectra.render/1",
  "url": "https://docs.example.com/guide",
  "final_url": "https://docs.example.com/guide/",
  "status": 200,
  "title": "Guide",
  "html": "<html>…DOM final…</html>",
  "text": "texte visible…",
  "responses": [ { "url": "https://docs.example.com/api/page.json", "status": 200, "mime": "application/json", "body": "{…}", "truncated": false } ],
  "documents": [ "https://docs.example.com/guide/" ],
  "blocked": [ { "url": "http://169.254.169.254/", "reason": "…", "ts": 1763660000100 } ],
  "wall": { "vendor": "Cloudflare", "kind": "challenge", "status": 403 },
  "console_errors": 0,
  "truncated": { "html": false, "text": false, "responses": false },
  "elapsed_ms": 2310
}
```

`wall` n'est présent que si le site a répondu par un contrôle anti-bot : `html` et `text` sont alors ceux du contrôle, **pas** le
contenu demandé, et ne doivent pas être indexés ([`IDENTITY.md`](IDENTITY.md)).

Limites (troncature signalée dans `truncated`) : HTML 3 Mio, texte 200 000 caractères, 1 000 réponses JSON,
1 Mio par corps, 20 Mio au total. `responses` n'est rempli qu'avec `--json-responses` (corps JSON des `fetch`/XHR
de statut 2xx/3xx). Les redirections ne sont pas listées saut par saut (`documents` donne les documents finaux).

## Protections (les 8 changements demandés par `WEB.md` §8)

| # | Demande | État |
|---|---|---|
| 1 | `capture(url, policy, session)` en contexte isolé, page fermée ensuite | fait (`spectra_cdp::render::capture`, outil `browser_render`, CLI `capture`) |
| 2 | Liste d'URL autorisées, navigation ET redirections, revérifiée à chaque saut | fait (`netpolicy` + garde Chrome `Fetch.requestPaused`) |
| 3 | Interception côté Chrome des sous-ressources et redirections | fait (mode `all` pour le rendu) |
| 4 | Assainir les noms de recettes ; rien hors `.spectra/recipes` | fait (`names::validate_name`, `names::contained`) |
| 5 | Refuser d'attacher un Chrome que Spectra n'a pas créé | fait (mode `auto` ; `mode=attach` explicite l'autorise) |
| 6 | `session_id` explicite, plus de défaut global pour les jobs concurrents, TTL de session inactive | fait (`session`, ramasse-miettes `SPECTRA_AGENT_IDLE_MIN`) ; plafond de RAM par session : non fait |
| 7 | `Network.getResponseBody` pour les JSON XHR/fetch | fait (`--json-responses`) |
| 8 | Port CDP lié à 127.0.0.1 avec jeton | adresse liée à 127.0.0.1 ; **jeton impossible** (Chrome n'en propose pas) |

Le contenu rendu reste une donnée **non fiable** (injection d'instructions possible) : à baliser côté appelant.
