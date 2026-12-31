# Spectra contre Playwright MCP : mesures du 2026-12-31

```sh
npm install @playwright/mcp@0.0.88      # dans un dossier hors dépôt
SPECTRA_EXE=<spectra-server> node tests/bench-playwright.mjs <dossier>/node_modules/@playwright/mcp/cli.js
```

**Méthode.** Spectra 0.1.0 et `@playwright/mcp` 0.0.88, même Chrome for Testing 159.0.8154.112, sans fenêtre et sans
bac à sable (root). Pages locales définies dans le script. 5 passes par scénario, ordre alterné, jamais les deux à la
fois ; médianes. Appels écrits à la main : une ref ou un libellé ne sert que s'il figure dans une réponse reçue. Le
succès est lu côté serveur (ou dans le texte reçu pour les lectures), jamais dans ce que dit l'outil. Jetons = caractères / 3,5
(**estimation**). S = Spectra, PW = Playwright MCP.

| Scénario | Appels S / PW | Caractères S / PW | ~Jetons S / PW | ms S / PW | Succès S / PW |
|---|---|---|---|---|---|
| a. Connexion (page courte) | 2 / 3 | 290 / 1037 | 83 / 296 | 622 / 1097 | 5/5 / 5/5 |
| b. Formulaire (8 champs, date comprise) | 2 / 3 | 1144 / 2055 | 327 / 587 | 1044 / 1183 | 5/5 / 5/5 |
| c. Clic puis résultat après fetch 1,2 s | 2 / 5 | 145 / 1307 | 41 / 373 | 1652 / 2816 | 5/5 / 5/5 |
| d. Clic qui finit en HTTP 422 (raison JSON) | 2 / 5 | 192 / 1068 | 55 / 305 | 1101 / 1115 | 5/5 / 5/5 |
| e. Lien ouvrant un onglet, le lire | 4 / 5 | 628 / 1446 | 179 / 413 | 1064 / 636 | 5/5 / 5/5 |
| f. Une ligne parmi 200, agir dessus | 2 / 3 | 4194 / 1496 | 1198 / 427 | 471 / 1200 | 5/5 / 5/5 |
| g. Parcours en 3 écrans | 7 / 7 | 653 / 1659 | 187 / 474 | 2644 / 3689 | 5/5 / 5/5 |
| h. Lire un long article (30 sections) | 2 / 2 | 11009 / 8326 | 3145 / 2379 | 120 / 549 | 5/5 / 5/5 |
| i1. Bouton dans un iframe (même origine) | 2 / 3 | 178 / 923 | 51 / 264 | 1112 / 1137 | 5/5 / 5/5 |
| i2. Bouton dans un iframe (autre origine) | 2 / 3 | 389 / 965 | 111 / 276 | 297 / 1149 | **0/5** / 5/5 |
| j. Bouton dans un shadow DOM | 2 / 3 | 145 / 857 | 41 / 245 | 1040 / 1114 | 5/5 / 5/5 |
| k. Glisser-déposer (HTML5) vers une zone | 2 / 3 | 171 / 962 | 49 / 275 | 562 / 1184 | 5/5 / 5/5 |
| l. Relever 5 pages d’une liste paginée | 2 / 3 | 521 / 1239 | 149 / 354 | 486 / 682 | 5/5 / 5/5 |
| **Total** | 33 / 48 | 19659 / 23340 | 5617 / 6669 | 12215 / 17551 | **60/65** / 65/65 |

| Hors scénarios | Spectra | Playwright MCP |
|---|---|---|
| `tools/list` | 38 outils, 17568 car. (~5019 j) ; `SPECTRA_TOOLS=core` : 17 outils, 8307 car. (~2373 j) | 25 outils, 21857 car. (~6245 j) |
| Démarrage à froid jusqu'à la première page | 505 ms | 476 ms |

## Où Spectra gagne

- **Échec HTTP (d)** : la réponse du clic donne le 422 et sa raison JSON. Playwright MCP n'indique que
  « Console: 1 errors » ; il faut deux appels réseau de plus. La page de test n'affiche rien à l'écran : une page qui
  affiche l'erreur réduirait l'écart.
- **Attente du réseau (c)** : le clic rend le résultat du fetch ; Playwright MCP rend la main avant.
- **Moins d'allers-retours** (33 contre 48) : la navigation rend l'état de la page, alors que Playwright MCP écrit
  l'instantané dans un fichier (il faut un `browser_snapshot` ou `browser_find` de plus).
- Réponses plus petites dans 11 scénarios sur 13, liste d'outils plus petite.

## Où Spectra perd

- **Iframe d'un autre site (i2)** : illisible par défaut, pour garder l'isolation des sites de Chrome. La réponse le dit
  et nomme l'hôte. Avec `SPECTRA_FRAMES=all` : 5/5, 2 appels, 190 caractères, 1121 ms (mesuré à part), au prix
  décrit dans [`SECURITY.md`](SECURITY.md). Playwright MCP y arrive sans rien changer.
- **Écrans montés par minuterie (g)** : le clic rend « … » avant l'écran suivant ; il faut un instantané de plus à chaque
  écran. Le script attend 500 ms avant chacun (comptées dans le temps).
- **Grandes pages** : la navigation renvoie d'office jusqu'à ~4000 caractères (f : 4194 contre 1496 avec `browser_find`) ;
  l'article complet coûte 11009 contre 8326.
- **Temps** : ouvrir un nouvel onglet et le lire (e) est plus lent ; le démarrage à froid est du même ordre.

Une première version de ce banc a révélé trois défauts, corrigés depuis : iframes du même site ignorées, champs date
qui répondaient « ok » sans rien écrire, 3 s perdues sur une page contenant une iframe d'un autre site.

## Limites

- Banc écrit par l'équipe de Spectra. Pages locales, qui ne représentent pas le web réel. Une seule machine (4 cœurs).
- Aucun LLM : suites d'appels écrites à la main, ajustées après des essais (des deux côtés). Un agent réel peut tâtonner
  davantage. Le temps de réflexion du modèle n'est pas compté.
- Playwright MCP regroupe ses actions avec `browser_run_code_unsafe` (exécution de code dans le serveur) : un client qui
  l'interdit ferait plus d'appels. Pour c, il attend 1 s fixe (`browser_wait_for`).
- Les fichiers `.playwright-mcp` ne sont pas comptés : le script ne les lit jamais.
