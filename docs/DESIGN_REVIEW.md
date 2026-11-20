# Revue de design avec profil de style

Outil MCP `browser_design_review` (module `spectra-cdp::design`). À partir d'un **profil de style** (un
fichier JSON que vous écrivez : règles, interdits, chiffres), Spectra :

1. capture la page à plusieurs largeurs (par défaut 375, 768, 1280, 1920) en thème **clair et sombre**
   (`Emulation.setDeviceMetricsOverride` + `Emulation.setEmulatedMedia` `prefers-color-scheme`) ;
   la taille d'écran et le thème sont **toujours restaurés** à la fin, même en cas d'erreur ;
2. enregistre les captures dans un dossier de sortie (`design-<L>x<H>-<thème>.jpg`, page entière, 16 000 px max) ;
3. exécute une **sonde JS** (`design_probe.js`) une fois par condition (largeur x thème) ;
4. évalue les règles du profil côté Rust (`evaluate_rules`, fonction pure) ;
5. rend un **rapport JSON stable** (`schema: "spectra.design-review/1"`) + un résumé texte de 25 lignes au plus.

Les règles non mesurables (jugement visuel) ne produisent pas de constat : elles deviennent des
`vision_requests` (voir « Point d'extension vision »).

## API Rust

```rust
StyleProfile::from_json(text) / StyleProfile::load(path)
ReviewOpts { out_dir, widths: Option<Vec<u32>>, themes: Option<Vec<String>>, save_screenshots, max_findings }
async fn review_page(page, &profile, &opts) -> Result<Review>
fn evaluate_rules(&profile, &[ProbeResult]) -> Vec<Finding>   // pur, sans navigateur
fn to_text(&Review) -> String                                  // <= 25 lignes
```

Priorité des largeurs/thèmes : `ReviewOpts` > profil (`widths`, `themes`) > défaut (375/768/1280/1920, light/dark).
Thèmes acceptés : `light`/`clair`, `dark`/`sombre`.

## Format du profil

Un seul objet JSON ; tout champ est optionnel. Exemple complet : [`design-profile.example.json`](design-profile.example.json).

```json
{
  "version": 1,
  "name": "Mon profil",
  "description": "texte libre",
  "widths": [375, 768, 1280, 1920],
  "themes": ["light", "dark"],
  "rules": [ { "id": "...", "type": "...", "severity": "majeur", "message": "...", "enabled": true, "...": "paramètres du type" } ],
  "visual_rules": [ "texte libre", { "id": "...", "text": "...", "question": "...", "severity": "mineur", "widths": [1280], "themes": ["light"] } ]
}
```

- `version` : 1 (absent = 1). Une version supérieure est refusée avec un message clair.
- Le profil est de la **donnée** : rien n'est exécuté ; les motifs regex sont compilés dans la sonde sous
  `try/catch` (un motif invalide est ignoré et signalé dans `notes`) et appliqués à des textes bornés à 300 caractères.
- Champs communs à toute règle : `id` (unique ; généré `<type>-<n>` si absent), `type`, `severity`
  (`bloquant` | `majeur` | `mineur` | `info`, défaut `majeur` ; alias anglais `blocker`/`major`/`minor`),
  `message` (texte ajouté aux constats de la règle), `enabled` (défaut `true`), `max_per_rule` (défaut 25 : au-delà,
  une ligne `info` « N autres constats omis »).
- Portée d'une règle : `widths` (liste), `min_width`, `max_width`, `themes`, `exclude_tags` (ex. `["svg"]`),
  `exclude_selectors` (sous-chaînes cherchées dans le sélecteur de l'élément).

### Types de règle

| `type` | Mesure | Paramètres (défaut) |
|---|---|---|
| `contrast` | ratio WCAG texte/fond ; le fond effectif remonte les ancêtres, alpha composé sur blanc ; alpha du texte et `opacity` de l'élément pris en compte | `min_ratio` (4.5), `large_min_ratio` (3.0), `large_px` (24), `large_bold_px` (18.66, gras >= 700), `include_uncertain` (false : fond avec image/dégradé/flou ignoré), `ignore_disabled` (true) |
| `overflow` | page qui défile en X ; éléments « coupables » dépassant le bord droit (seulement si la page déborde) ; contenu qui déborde de sa boîte (`spill`) ; contenu rogné sans ellipse (`clipped`) | `tolerance_px` (1), `check` (`["page","culprits","spill","clipped"]`) |
| `touch_target` | taille mini des éléments interactifs (a[href], button, input, select, textarea, summary, rôles ARIA, tabindex >= 0, onclick) et écart entre cibles | `min_size` (44), `min_gap` (8 ; 0 = pas de test), `gap_exempt_size` (= `min_size` : deux cibles toutes deux >= à cette taille sont exemptées de l'écart), `max_viewport_width` (aucun), `ignore_inline` (true : lien dans une phrase), `ignore_disabled` (true) |
| `density` | sous-contrôles activés par leur seul paramètre | `min_font_px`, `max_line_chars` (longueur de ligne estimée par mesure canvas, blocs >= 60 car.), `max_interactive_per_screen`, `max_text_blocks_per_screen` (écran = tranche de la hauteur de viewport ; on retient le pire) |
| `spacing_scale` | marges/paddings/gaps multiples d'un pas | `step` (4), `tolerance` (0.5), `allow` (exceptions en px), `properties` (`padding`, `margin` = haut/bas, `margin-inline` = gauche/droite, `gap` ; défaut `padding`,`margin`,`gap`). Les marges horizontales sont exclues par défaut car `margin: auto` donne des valeurs calculées arbitraires |
| `palette` | couleurs du texte, du fond propre et des bordures | `allowed` (hex), `tolerance` (12, distance RVB), `ignore_neutral` (true : gris ignorés pour `allowed`), `forbidden` (hex), `forbidden_tolerance` (6), `forbidden_hues` (`[{name, from, to, min_saturation 0.25, min_lightness 0.08, max_lightness 0.95}]`, degrés 0-360, plage qui peut passer par 0), `properties` (`color`,`background`,`border`) |
| `typography` | familles (première famille de `font-family`, minuscules) et tailles | `allowed_families`, `max_families`, `allowed_sizes` (px), `size_tolerance` (0.5) |
| `radius_shadow` | rayons de bord et ombres | `max_radius`, `allowed_radii`, `allow_pill` (true), `forbid_shadow`, `max_blur`, `max_spread`, `max_alpha`, `max_layers`, `forbid_inset`, `forbid_glow` (ombre sans décalage avec flou >= `glow_min_blur`, 8), `forbid_text_shadow`, `radius_tolerance` (0.5) |
| `forbid_css` | propriété CSS calculée dont la valeur correspond à un motif | `forbid`: `[{property, pattern, message}]` (ou forme à plat `property` + `pattern`). Sans `pattern` : toute valeur non neutre est interdite |
| `forbid_selector` | éléments visibles correspondant à un sélecteur CSS | `selectors` (liste) ou `selector` |
| `forbid_text_regex` | texte propre d'un élément correspondant à un motif | `patterns` (liste) ou `pattern`, `flags` (`"i"`) |
| `forbid_important` | déclarations `!important` (attributs `style` + feuilles lisibles) | `max` (0) |

Un `type` inconnu produit un constat `info` (« type de règle inconnu ») et la règle est ignorée.

## Format du rapport

```json
{
  "schema": "spectra.design-review/1",
  "url": "http://localhost:5173/",
  "profile": { "name": "Mon profil", "version": 1 },
  "conditions": [ { "width": 375, "height": 812, "theme": "light", "screenshot": "out/design-375x812-light.jpg" } ],
  "findings": [
    {
      "id": "contraste-texte-3f9a12cc",
      "rule": "contraste-texte",
      "severity": "majeur",
      "message": "contraste 2.85:1 < 4.5:1 requis (texte #999999 sur fond #ffffff, 16px)",
      "element": { "selector": "p.low", "tag": "p", "text": "Texte gris clair peu contrasté",
                   "rect": { "x": 0, "y": 69.5, "w": 375, "h": 44 } },
      "condition": { "width": 375, "theme": "dark", "widths": [375, 1280], "themes": ["dark", "light"] },
      "measured": 2.85,
      "expected": 4.5,
      "source": "probe"
    }
  ],
  "summary": { "counts": { "bloquant": 0, "majeur": 1, "mineur": 0, "info": 0 }, "total": 1, "omitted": 0, "passed": false },
  "vision_requests": [ { "rule": "sobriete", "question": "...", "severity": "majeur", "screenshots": ["out/design-1280x900-light.jpg"] } ],
  "notes": [ "375px/light: 1 shadow root(s) non parcourus" ]
}
```

- `findings[].id` est stable (règle + sous-contrôle + sélecteur) : le même constat garde le même `id` d'une exécution à l'autre.
- **Dédoublonnage** : un même constat (règle, sous-contrôle, élément) vu à plusieurs largeurs/thèmes est **une seule ligne** ;
  `condition.widths`/`themes` listent toutes les conditions, `condition.width`/`theme` sont la première (la plus petite largeur, premier thème par ordre alphabétique).
- `rect` est en coordonnées de PAGE (défilement inclus), en pixels CSS. Le sélecteur est court et stable
  (`tag#id`, `[data-testid]`, classes non générées, jusqu'à 4 niveaux, sinon `:nth-of-type`).
- Tri : gravité, puis règle, puis position verticale. `max_findings` (défaut côté outil : 60) borne la liste ;
  `summary.total` et `summary.counts` comptent AVANT la borne, `summary.omitted` donne le nombre retiré.
- `summary.passed` = aucun constat `bloquant` ni `majeur`.
- `to_text` : <= 25 lignes (`[gravité] règle | sélecteur | message (mesuré X / attendu Y) [largeurs]`).
- `measured`/`expected` : nombre, chaîne ou liste selon la règle.

## Point d'extension vision

Aucune clé d'API, aucun appel réseau dans Spectra. Les règles de `visual_rules` (« hiérarchie claire »,
« patte maison ») sont transformées en `vision_requests` : `{ rule, question, severity, screenshots[] }`
où `screenshots` sont les chemins des captures de la portée de la règle (`widths`/`themes` de la règle visuelle).
Question par défaut : « La page respecte-t-elle cette règle de style : « … » ? Cite les éléments fautifs… ».

- **Sans `SPECTRA_VISION_CMD`** : le rapport liste les `vision_requests` ; l'agent qui sait lire des images ouvre les
  captures et tranche.
- **Avec `SPECTRA_VISION_CMD`** : Spectra exécute cette commande via le shell de la plateforme (`cmd /C` sous Windows,
  `sh -c` ailleurs), délai **120 s** (processus tué au-delà). Elle reçoit sur **stdin** :

  ```json
  { "schema": "spectra.design-vision/1", "url": "...", "profile": {"name": "...", "version": 1},
    "vision_requests": [ { "rule": "...", "question": "...", "severity": "...", "screenshots": ["chemin.jpg"] } ] }
  ```

  et écrit sur **stdout** un JSON `{"findings":[ ... ]}` dont chaque constat suit le format de `findings` ci-dessus
  (tous les champs sont facultatifs ; `rule`, `severity`, `message`, `element`, `condition` suffisent). Spectra force
  `source: "vision"`, normalise la gravité, génère un `id` s'il manque et fusionne ces constats avec les mesures
  (comptés dans `summary`). Un code de sortie non nul, un JSON invalide ou un dépassement de délai n'échouent pas la revue :
  l'incident est consigné dans `notes`.
- Les chemins de captures n'existent que si `save_screenshots` est vrai (sinon une note le signale).

Exemple minimal de commande : `SPECTRA_VISION_CMD="node vision-juge.mjs"` où le script lit stdin, appelle le modèle de
votre choix sur les images et imprime `{"findings":[{"rule":"sobriete","severity":"majeur","message":"Halo décoratif autour des cartes","element":{"selector":"section.cards","text":"","rect":{"x":0,"y":400,"w":1280,"h":320}},"condition":{"width":1280,"theme":"light"}}]}`.

## Sonde JS : ce qu'elle fait et ses limites

`design_probe.js` (injecté avec `include_str!`) : une exécution **synchrone** par condition, rend une chaîne JSON.
Elle ne modifie pas la page (lecture seule : `getComputedStyle`, `getBoundingClientRect`, canvas hors DOM).

- Rend <= 400 éléments pertinents (visibles ; priorité : débordants > interactifs > avec texte > boîtes décorées), en ordre DOM.
  `total_elements` et `truncated` disent ce qui a été retenu. Les comptes par famille, taille de police et par écran
  (`bands`) portent sur TOUS les éléments visibles ; les règles `forbid_*` aussi.
- **Non couvert** : le **shadow DOM** (ouvert ou fermé) et les **iframes** ne sont pas parcourus (comptés, signalés dans
  `notes`) : une application en Web Components ou en iframe sera sous-mesurée. Les feuilles de style inter-origines ne sont
  pas lisibles (`forbid_important` les ignore, signalé). Le fond effectif ignore `opacity` des ancêtres, `mix-blend-mode`,
  images et dégradés de fond (élément marqué incertain et exclu du contraste par défaut) ; la famille de police est la
  famille DEMANDÉE, pas la police réellement rendue (pas de repli détecté) ; les couleurs non sRGB (oklch, color()) sont
  converties via un canvas.
- Pages React/Vite : mesurer après le chargement (la revue attend la stabilité du DOM puis 250 ms après chaque changement
  de taille/thème) ; les écrans qui n'adaptent pas leurs styles à `prefers-color-scheme` donneront deux fois le même thème
  (la sonde relève `scheme` et une note est ajoutée si l'émulation n'a pas pris).
- Hauteurs d'émulation : 812 px (largeur <= 480), 1024 px (<= 1024), 900 px au-delà ; écran non mobile (`mobile: false`),
  facteur d'échelle 1. L'état d'émulation d'origine n'est pas lisible : il est remis à zéro (`clearDeviceMetricsOverride`
  + thème vide), pas à l'éventuelle valeur posée avant la revue.

## Ce qui n'est pas vérifié en réel

- La sonde a été exécutée dans un vrai Chrome headless (page de test à 375 px clair et 1280 px sombre) : mesures, fonds
  composés, ombres, motifs invalides ignorés. Le test Rust `sortie_reelle_de_la_sonde_est_evaluee` rejoue un extrait de
  cette sortie réelle.
- `review_page` (émulation CDP + captures + restauration) et la commande de vision (`SPECTRA_VISION_CMD`) ne sont couverts
  par aucun test automatique : seule la logique pure (`evaluate_rules`, `assemble_review`, `parse_vision_output`,
  `to_text`) l'est.
- Pas de mesure sur de gros sites (> 5 000 éléments) : le parcours s'arrête à 25 000 nœuds (noté dans `notes`).
