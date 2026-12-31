# Reprendre le projet après une pause

État au 2026-12-31. Rien n'expire dans Spectra : ni service, ni clé, ni jeton. Deux choses vieillissent seules,
les dépendances et Chrome.

## Dans l'ordre

1. **Dépendances.** `cargo install cargo-audit && cargo audit`, puis `cargo update -p <crate>` pour chaque alerte.
   Le 2026-12-31, il reste deux alertes sur `rmcp` (RUSTSEC-2026-0189 et RUSTSEC-2026-0462) : elles visent ses
   transports HTTP, que Spectra ne compile pas (stdio seulement). Les corriger demande de changer
   de version majeure de `rmcp`.
2. **Chrome.** Spectra utilise le Chrome installé, donc une version plus récente que celle testée ici (159). Lancer
   les suites suffit à voir ce qui a bougé.
3. **Suites**, avec un binaire à jour (`cargo build --release`) :

   ```sh
   cargo test --workspace
   for t in smoke security effects lifecycle identity loop agents; do node tests/$t.mjs || echo "ÉCHEC $t"; done
   ```

   L'image se vérifie avec `docker build -t spectra . && node tests/container.mjs spectra`.
4. **Comparatif** : `tests/bench-playwright.mjs`, mode d'emploi en tête de fichier.

## Où regarder si Chrome casse quelque chose

| Symptôme | Fichier |
|---|---|
| Chrome ne démarre pas, option refusée | `crates/spectra-cdp/src/launcher.rs` |
| Page vide, éléments absents | `raw_ax.rs`, `frames.rs`, `lens.rs` |
| Actions trop lentes ou rendues trop tôt | `effects.rs`, `network.rs` |
| Adresse interne non bloquée | `observers.rs`, `frame_guard.rs`, `netpolicy.rs` |

## Limites connues

- Les murs anti-robots sont reconnus sur des pages reconstituées, pas sur les sites eux-mêmes.
- L'identité signée (`docs/IDENTITY.md`) n'a pas été essayée avec une clé enregistrée chez un hébergeur.
- La CI Windows et macOS ne lance que `lifecycle`, `identity` et `effects`.
- `chromiumoxide` 0.7 dépend de `async-std`, qui n'est plus maintenu.
