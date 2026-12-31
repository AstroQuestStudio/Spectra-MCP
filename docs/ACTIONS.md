# Actions : ce que l'agent apprend de ce qu'il fait

`browser_click`, `browser_type`, `browser_select_option`, `browser_hover`, `browser_press`, `browser_drag`,
`browser_fill_form` et `browser_act_sequence` partagent ces règles.

## La réponse contient l'effet de l'action

Spectra suit les requêtes parties depuis l'action (données, scripts, document) et attend leur fin, puis un DOM
calme, avant de rendre le diff.

```
ok click Enregistrer
= aucun changement
⚠ POST /api/clients → 422 : {"erreur":"adresse déjà prise"}
⚠ exception : Uncaught Error: boum (app.js:12:5)
⏳ toujours en cours : GET /api/notifications
↗ nouvel onglet p3F… https://site/facture — browser_tabs action=select page_id=p3F…
```

- **`⚠`** : requête en échec (avec le début de la réponse si c'est du JSON ou du texte) ou exception. Les
  paramètres d'adresse (`?…`) ne sont jamais recopiés.
- **`⏳`** : l'attente est plafonnée à `SPECTRA_ACTION_WAIT_MS` (4 000 ms par défaut, 0 pour ne pas attendre).
  Une adresse qui atteint le plafond n'est plus attendue sur cet onglet, mais reste signalée.
- **`↗`** : onglet ouvert par la page. Il appartient à l'agent dont la page l'a ouvert, qui reste sur sa page
  tant qu'il ne le sélectionne pas.

Limite : une requête lancée par une minuterie plus de 100 ms environ après l'action (recherche à la frappe) n'est
pas attendue si l'action a déjà changé la page. Utiliser `browser_wait_for`.

## Ref ou libellé

`ref` accepte une ref (`e12`) ou le libellé **exact** : `Valider`, `bouton Valider`, `Ligne 3 > Supprimer`.
Casse, accents et ponctuation finale sont ignorés. Rien n'est deviné : un libellé absent, approchant ou porté par
plusieurs éléments est une erreur qui liste les candidats avec leurs refs.

`browser_fill_form` garde sa recherche plus souple de champs.

`browser_drag` accepte aussi le texte exact affiché par un élément sans rôle, comme une zone de dépôt.

## Dates, heures, couleurs, curseurs

Un champ date est un seul champ (`[e3 date Départ ="2026-03-14"]`). Sa valeur s'écrit d'un bloc, au format du
navigateur : `2026-03-14`, `08:30`, `2026-03-14T08:30`, `2026-03`, `2026-W11`, `#1a2b3c`. Une valeur refusée est
une erreur qui donne le format ; `14/03/2026` n'est pas interprété.

## Iframes

Le contenu d'une iframe du même site apparaît sous une ligne `<iframe titre>` et se manipule comme le reste de la
page. Celui d'un autre site est annoncé mais pas lu : voir `SPECTRA_FRAMES` dans [`SECURITY.md`](SECURITY.md).

## Un parcours en un appel

```json
{ "actions": [
  { "op": "click", "ref": "Commencer" },
  { "op": "type",  "ref": "Prénom", "value": "Zoé" },
  { "op": "click", "ref": "Continuer" },
  { "op": "wait",  "value": "Bienvenue Zoé" } ] }
```

À partir de la deuxième étape, un libellé peut désigner un élément qui n'existe pas encore : il est attendu
jusqu'à 5 s, comme le texte de `wait`. La séquence s'arrête à la première étape qui échoue.

## Liste d'outils réduite

`SPECTRA_TOOLS` : `core` (17 outils pour naviguer, lire et agir), des noms (`core,browser_audit`) ou des retraits
(`-browser_evaluate`). Un outil retiré n'est ni listé ni appelable.

Tests : `node tests/effects.mjs`.
